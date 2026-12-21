//! Pairing an Apple TV, end to end (TP1: the Apple TV device kind turned on,
//! paired by a code shown on the TV and approved on the primary).
//!
//! The TV asks over HTTP (`POST /v1/tv/pair/start`), shows the six digits it is
//! given, and polls (`POST /v1/tv/pair/poll`) with a secret only it holds. An
//! approver on the primary, a *local* admin client (the CLI or the Mac app),
//! reads the code off the TV's screen and approves or denies it. Real daemon
//! front end (`tests/support/ws_rig.rs`), a tempdir registry, loopback sockets.
//!
//! What these pin, from outside: what the TV is told and when; that only a
//! local admin client on the primary can decide a request (never a paired
//! device, never a satellite's uplink); that a TV code opens nothing but the
//! approver's verb, and no other code opens a TV; that a TV is read-only
//! (View, never Act) and its token buys no WebSocket, no watch route and no
//! voice summary; and that neither a code, a poll secret nor a token is logged.
//!
//! Every test carries a `// Bites:` line: the change to the daemon that would
//! make it fail.

use std::time::Duration;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use chrono::Utc;
use futures::{SinkExt, StreamExt};
use nostromo::device_cli;
use nostromo::ipc::act::{ActProof, ActTier, ActTierChange};
use nostromo::ipc::devices::{
    ActGrantError, DeviceKind, DeviceRegistry, DeviceSummary, Egress, PairRefusedReason, RevokedBy,
    SatelliteAdmin,
};
use nostromo::ipc::peer::{is_refusal, kind_allows};
use nostromo::ipc::protocol::{
    ClientMsg, MotherActionKind, PermissionDecision, ServerMsg, SessionAction, Topic,
    TvRequestInfo, PROTOCOL_VERSION,
};
use nostromo::ipc::uplink_wire::UplinkFrame;
use nostromo::ipc::DaemonClient;
use serde_json::{json, Value};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

#[path = "support/ws_rig.rs"]
mod rig;
use rig::*;
#[path = "support/watch_rig.rs"]
mod watch;
use watch::*;

const START: &str = "/v1/tv/pair/start";
const POLL: &str = "/v1/tv/pair/poll";
const UNPAIR: &str = "/v1/tv/unpair";
const FIVE_MINUTES_MS: i64 = 5 * 60 * 1000;

// ── the TV's side ─────────────────────────────────────────────────────────────

/// What a TV is told when it asks.
#[derive(Debug, Clone)]
struct Ask {
    request_id: String,
    code: String,
    poll_secret: String,
    expires_at_ms: i64,
}

async fn start_raw(port: u16, body: &Value) -> Http {
    exchange(port, &post(START, None, &body.to_string())).await
}

/// A start that must have been taken.
async fn start(rig: &Rig, name: Option<&str>) -> Ask {
    let body = match name {
        Some(n) => json!({ "name": n }),
        None => json!({}),
    };
    let resp = start_raw(rig.ws_port, &body).await;
    assert_eq!(resp.status, 200, "{}", resp.text());
    let v = resp.json();
    Ask {
        request_id: v["request_id"].as_str().expect("request_id").to_string(),
        code: v["code"].as_str().expect("code").to_string(),
        poll_secret: v["poll_secret"].as_str().expect("poll_secret").to_string(),
        expires_at_ms: v["expires_at_ms"].as_i64().expect("expires_at_ms"),
    }
}

async fn poll_raw(port: u16, request_id: &str, secret: &str) -> Http {
    let body = json!({ "request_id": request_id, "poll_secret": secret }).to_string();
    exchange(port, &post(POLL, None, &body)).await
}

async fn poll(rig: &Rig, ask: &Ask) -> Http {
    poll_raw(rig.ws_port, &ask.request_id, &ask.poll_secret).await
}

/// The `state` of a poll that must have answered 200.
async fn poll_state(rig: &Rig, ask: &Ask) -> String {
    let resp = poll(rig, ask).await;
    assert_eq!(resp.status, 200, "{}", resp.text());
    resp.json()["state"]
        .as_str()
        .unwrap_or_else(|| panic!("a state: {}", resp.text()))
        .to_string()
}

async fn unpair(port: u16, token: &str) -> Http {
    exchange(port, &post(UNPAIR, Some(token), "{}")).await
}

fn retry_after(resp: &Http) -> u64 {
    resp.header("Retry-After")
        .and_then(|v| v.parse().ok())
        .unwrap_or_else(|| panic!("a numeric Retry-After: {}", resp.text()))
}

// ── the approver's side ───────────────────────────────────────────────────────

#[derive(Debug)]
struct Decision {
    ok: bool,
    device_id: Option<String>,
    name: Option<String>,
    error: Option<String>,
}

async fn decide(conn: &mut Conn, approve: bool, code: &str) -> Decision {
    let rid = request_id();
    let msg = if approve {
        ClientMsg::DeviceTvApprove {
            request_id: rid.clone(),
            code: code.to_string(),
        }
    } else {
        ClientMsg::DeviceTvDeny {
            request_id: rid.clone(),
            code: code.to_string(),
        }
    };
    conn.send(&msg).await;
    let reply = conn
        .next_matching("the answer to the decision", |m| {
            matches!(m, ServerMsg::DeviceTvApproveResp { request_id, .. } if *request_id == rid)
                || matches!(m, ServerMsg::DeviceAdminError { request_id, .. } if *request_id == rid)
        })
        .await;
    match reply {
        ServerMsg::DeviceTvApproveResp {
            ok,
            device_id,
            name,
            error,
            ..
        } => Decision {
            ok,
            device_id,
            name,
            error,
        },
        other => panic!("the decision was answered with an admin error: {other:?}"),
    }
}

async fn approve(conn: &mut Conn, code: &str) -> Decision {
    decide(conn, true, code).await
}

async fn deny(conn: &mut Conn, code: &str) -> Decision {
    decide(conn, false, code).await
}

/// The open requests as the approver is told of them, and the raw frame.
async fn requests(conn: &mut Conn) -> (Vec<TvRequestInfo>, String) {
    let rid = request_id();
    conn.send(&ClientMsg::DeviceTvRequests {
        request_id: rid.clone(),
    })
    .await;
    let reply = conn
        .next_matching("the open TV requests", |m| {
            matches!(m, ServerMsg::DeviceTvRequestsResp { request_id, .. } if *request_id == rid)
        })
        .await;
    let raw = conn
        .raw
        .iter()
        .rev()
        .find(|r| {
            serde_json::from_str::<Value>(r)
                .is_ok_and(|v| v["request_id"] == json!(rid) && v["requests"].is_array())
        })
        .cloned()
        .expect("the raw frame");
    match reply {
        ServerMsg::DeviceTvRequestsResp { requests, .. } => (requests, raw),
        _ => unreachable!(),
    }
}

async fn open_names(conn: &mut Conn) -> Vec<String> {
    requests(conn).await.0.into_iter().map(|r| r.name).collect()
}

/// A local admin connection (the CLI or the Mac app), subscribed to the device list.
async fn admin(rig: &Rig) -> Conn {
    rig.unix(vec![Topic::Devices], false).await
}

// ── a paired TV ───────────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
struct PairedTv {
    device_id: String,
    token: String,
    name: String,
}

/// Start, approve on `admin`, poll: the whole pairing.
async fn pair_tv(rig: &Rig, admin: &mut Conn, name: Option<&str>) -> PairedTv {
    let ask = start(rig, name).await;
    let decision = approve(admin, &ask.code).await;
    assert!(decision.ok, "{decision:?}");
    let resp = poll(rig, &ask).await;
    assert_eq!(resp.status, 200, "{}", resp.text());
    let body = resp.json();
    assert_eq!(body["state"], "approved", "{body}");
    let device_id = body["device_id"].as_str().unwrap().to_string();
    let token = body["token"].as_str().unwrap().to_string();
    let name = tvs(rig)
        .into_iter()
        .find(|d| d.id == device_id)
        .expect("the TV is listed")
        .name;
    PairedTv {
        device_id,
        token,
        name,
    }
}

fn tvs(rig: &Rig) -> Vec<DeviceSummary> {
    rig.registry
        .summaries(|_| false)
        .0
        .into_iter()
        .filter(|d| d.kind == DeviceKind::AppleTv)
        .collect()
}

fn no_tv_in_the_registry(rig: &Rig) -> bool {
    tvs(rig).is_empty()
}

/// A six-digit code that is none of `avoid`.
fn some_other_code(avoid: &[&str]) -> String {
    (0..1_000_000u32)
        .map(|n| format!("{n:06}"))
        .find(|c| !avoid.contains(&c.as_str()))
        .unwrap()
}

fn is_base64url_32_bytes(s: &str) -> bool {
    s.len() == 43 && URL_SAFE_NO_PAD.decode(s).is_ok_and(|b| b.len() == 32)
}

// ═════════════════════════════════════════════════════════════════════════════
// TP1-1: a TV asks, shows a code, is approved on the primary, and is paired
// ═════════════════════════════════════════════════════════════════════════════

// Bites: `start` not answering with all four fields, or a code that is not six
// digits, a poll secret that is not 32 random bytes, or a lifetime other than five minutes.
#[tokio::test]
async fn a_tv_that_asks_is_given_a_six_digit_code_a_secret_of_its_own_and_five_minutes() {
    let rig = Rig::new().await;
    let before = now_ms() as i64;
    let resp = start_raw(rig.ws_port, &json!({ "name": "Living Room" })).await;
    assert_eq!(resp.status, 200, "{}", resp.text());
    assert_eq!(resp.header("Content-Type"), Some("application/json"));
    assert_eq!(
        resp.header("Cache-Control"),
        Some("no-store"),
        "the reply carries a code and a secret"
    );
    let v = resp.json();
    let mut keys: Vec<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        ["code", "expires_at_ms", "poll_secret", "request_id"],
        "{v}"
    );
    assert!(v["request_id"].as_str().is_some_and(|s| !s.is_empty()));
    let code = v["code"].as_str().unwrap();
    assert!(
        code.len() == 6 && code.chars().all(|c| c.is_ascii_digit()),
        "{code:?}"
    );
    assert!(
        is_base64url_32_bytes(v["poll_secret"].as_str().unwrap()),
        "{v}"
    );
    let expires = v["expires_at_ms"].as_i64().unwrap();
    assert!(
        expires >= before + FIVE_MINUTES_MS - 2_000
            && expires <= now_ms() as i64 + FIVE_MINUTES_MS + 2_000,
        "five minutes from now: {expires} vs {before}"
    );

    // A second TV is given a secret and an id of its own.
    let again = start(&rig, Some("Den")).await;
    assert_ne!(again.poll_secret, v["poll_secret"].as_str().unwrap());
    assert_ne!(again.request_id, v["request_id"].as_str().unwrap());
}

// Bites: approving not creating an `appletv` record (a phone kind, no record),
// or the tier not being View, or the poll not handing over the token.
#[tokio::test]
async fn an_approved_tv_collects_a_token_and_is_listed_as_an_apple_tv_on_the_view_tier() {
    let rig = Rig::new().await;
    let mut admin = admin(&rig).await;
    let ask = start(&rig, Some("Living Room")).await;

    // Pending until someone decides.
    let resp = poll(&rig, &ask).await;
    assert_eq!(resp.status, 200);
    assert_eq!(resp.json(), json!({ "state": "pending" }));
    assert!(
        no_tv_in_the_registry(&rig),
        "nothing exists before approval"
    );

    let decision = approve(&mut admin, &ask.code).await;
    assert!(decision.ok, "{decision:?}");
    assert_eq!(decision.error, None);
    assert_eq!(decision.name.as_deref(), Some("Living Room"));
    let approved_id = decision
        .device_id
        .expect("the approver is told the device id");

    let resp = poll(&rig, &ask).await;
    assert_eq!(resp.status, 200, "{}", resp.text());
    let body = resp.json();
    assert_eq!(body["state"], "approved");
    assert_eq!(body["device_id"], json!(approved_id));
    let token = body["token"].as_str().expect("token").to_string();
    assert!(token.len() >= 32, "an unguessable token");
    assert_eq!(body["primary"]["port"], json!(rig.ws_port));
    assert!(body["primary"]["addresses"]
        .as_array()
        .unwrap()
        .iter()
        .any(|a| a == "127.0.0.1"));
    assert!(body["primary"]["name"]
        .as_str()
        .is_some_and(|n| !n.is_empty()));

    // Its own device: kind appletv, View, listed as a device and not a host.
    assert_eq!(
        rig.registry.kind_of(&approved_id),
        Some(DeviceKind::AppleTv)
    );
    let (devices, hosts) = rig.registry.summaries(|_| false);
    assert!(hosts.is_empty());
    let listed = devices
        .iter()
        .find(|d| d.id == approved_id)
        .expect("listed");
    assert_eq!(listed.kind, DeviceKind::AppleTv);
    assert_eq!(listed.name, "Living Room");
    assert_eq!(listed.tier, Some(ActTier::Watch), "View, never Act");
    assert_eq!(listed.act_key_fingerprint, None);
    assert!(listed.revoked_at.is_none());

    // What the Mac app reads off the wire.
    let (wire_devices, _) = admin.device_list().await;
    let on_wire = wire_devices.iter().find(|d| d.id == approved_id).unwrap();
    assert_eq!(
        serde_json::to_value(on_wire).unwrap()["kind"],
        json!("appletv")
    );

    // The registry holds a hash of the token, never the token.
    let file = std::fs::read_to_string(&rig.registry_path).unwrap();
    assert!(!file.contains(&token), "the token is in devices.json");
    assert!(
        file.contains(&token_hash(&token)),
        "control: the record was saved with the token's hash"
    );
    assert!(!contains_digit_run(&file, &ask.code));
    assert!(!file.contains(&ask.poll_secret));
}

// Bites: the kind column reading anything but "Apple TV", or the tier column not "view".
#[tokio::test]
async fn nostromo_device_list_shows_a_paired_tv_as_an_apple_tv_on_the_view_tier() {
    let rig = Rig::new().await;
    let mut admin = admin(&rig).await;
    let tv = pair_tv(&rig, &mut admin, Some("Living Room")).await;
    let (devices, hosts) = rig.registry.summaries(|_| false);
    let text = device_cli::format_device_list(&devices, &hosts, false, Utc::now());
    let row = text
        .lines()
        .find(|l| l.contains(&tv.name))
        .unwrap_or_else(|| panic!("no row for the TV in:\n{text}"));
    assert!(row.contains("Apple TV"), "{text}");
    assert!(
        row.split_whitespace().any(|w| w == "view"),
        "the tier column says view: {text}"
    );
    assert!(
        !row.contains("Apple Watch") && !row.contains("iPhone"),
        "{text}"
    );
}

// Bites: delivering the token without closing the request (a second poll would
// hand it over again), or closing it without ever handing it over.
#[tokio::test]
async fn the_token_is_delivered_once_and_the_request_then_closes() {
    let rig = Rig::new().await;
    let mut admin = admin(&rig).await;
    let ask = start(&rig, None).await;
    assert!(approve(&mut admin, &ask.code).await.ok);

    let first = poll(&rig, &ask).await;
    assert_eq!(first.json()["state"], "approved");
    let second = poll(&rig, &ask).await;
    assert_eq!(second.status, 404, "{}", second.text());
    assert_eq!(second.error(), "not_found");
    assert!(
        !second
            .text()
            .contains(first.json()["token"].as_str().unwrap()),
        "the token went out twice"
    );
    assert_eq!(tvs(&rig).len(), 1, "one TV was made, not two");
}

// Bites: a poll that answers for a request id alone, or that reveals whether an id exists.
#[tokio::test]
async fn a_poll_needs_both_the_request_id_and_the_secret_and_a_wrong_one_does_not_spend_the_answer()
{
    let rig = Rig::new().await;
    let mut admin = admin(&rig).await;
    let ask = start(&rig, None).await;
    let other = start(&rig, None).await;
    assert!(approve(&mut admin, &ask.code).await.ok);

    let cases: Vec<(&str, String, String)> = vec![
        ("a wrong secret", ask.request_id.clone(), "A".repeat(43)),
        (
            "another request's secret",
            ask.request_id.clone(),
            other.poll_secret.clone(),
        ),
        (
            "an unknown id",
            "pair_nosuchrequest".to_string(),
            ask.poll_secret.clone(),
        ),
        ("an empty secret", ask.request_id.clone(), String::new()),
    ];
    for (what, id, secret) in cases {
        let resp = poll_raw(rig.ws_port, &id, &secret).await;
        assert_eq!(resp.status, 404, "{what}: {}", resp.text());
        assert_eq!(resp.error(), "not_found", "{what}");
        assert!(!resp.text().contains("token"), "{what}");
    }
    // None of those took the token: the right poll still gets it.
    assert_eq!(poll_state(&rig, &ask).await, "approved");
    // And the other TV's request is untouched.
    assert_eq!(poll_state(&rig, &other).await, "pending");
}

// Bites: an approval that does not use the code up (the same code opening a second record).
#[tokio::test]
async fn a_code_is_single_use() {
    let rig = Rig::new().await;
    let mut admin = admin(&rig).await;
    let ask = start(&rig, None).await;
    assert!(approve(&mut admin, &ask.code).await.ok);
    let again = approve(&mut admin, &ask.code).await;
    assert!(!again.ok, "{again:?}");
    assert_eq!(again.device_id, None);
    assert!(again.error.is_some());
    // Collected, and still no second use.
    assert_eq!(poll_state(&rig, &ask).await, "approved");
    let after = approve(&mut admin, &ask.code).await;
    assert!(!after.ok, "{after:?}");
    assert_eq!(tvs(&rig).len(), 1);
}

// ── the name ──────────────────────────────────────────────────────────────────

// Bites: the TV's own name being dropped, left uncleaned, uncapped at 64
// characters, or an empty one not falling back to "Apple TV".
#[tokio::test]
async fn a_tv_is_called_what_it_asked_cleaned_and_an_empty_name_is_apple_tv() {
    let rig = Rig::new().await;
    let mut admin = admin(&rig).await;
    let long = "a".repeat(100);
    let cases: Vec<(Option<&str>, String)> = vec![
        (Some("Living Room"), "Living Room".into()),
        (Some("  Bedroom\u{1b}\u{202e}  "), "Bedroom".into()),
        (Some("\u{1b}Kit\u{7}chen"), "Kitchen".into()),
        (Some(long.as_str()), "a".repeat(64)),
        (Some(""), "Apple TV".into()),
        (None, "Apple TV 2".into()),
        (Some("   "), "Apple TV 3".into()),
        (Some("\u{200b}\u{1b}"), "Apple TV 4".into()),
    ];
    for (asked, want) in cases {
        let tv = pair_tv(&rig, &mut admin, asked).await;
        assert_eq!(tv.name, want, "asked for {asked:?}");
    }
}

// Bites: unique-naming only the watch (two TVs with one name), or letting a TV
// name itself like another device kind's reserved label.
#[tokio::test]
async fn a_second_tv_with_the_same_or_no_name_is_numbered() {
    let rig = Rig::new().await;
    let mut admin = admin(&rig).await;
    let a = pair_tv(&rig, &mut admin, None).await;
    let b = pair_tv(&rig, &mut admin, None).await;
    let c = pair_tv(&rig, &mut admin, Some("Den")).await;
    let d = pair_tv(&rig, &mut admin, Some("Den")).await;
    assert_eq!(
        [&a.name, &b.name, &c.name, &d.name],
        ["Apple TV", "Apple TV 2", "Den", "Den 2"]
    );
}

// Bites: the approver's list showing the raw name the TV sent.
#[tokio::test]
async fn the_approver_sees_the_cleaned_name_while_the_request_is_open() {
    let rig = Rig::new().await;
    let mut admin = admin(&rig).await;
    start(&rig, Some("Den\u{1b}\u{202e}")).await;
    start(&rig, None).await;
    assert_eq!(open_names(&mut admin).await, ["Den", "Apple TV"]);
}

// Bites: a name that is not a string being accepted, or a body that is not an object.
#[tokio::test]
async fn a_start_that_is_not_a_json_object_with_a_string_name_is_malformed() {
    let rig = Rig::new().await;
    for body in [
        "not json",
        "[]",
        "\"Living Room\"",
        "42",
        "null",
        "",
        "{\"name\": 7}",
        "{\"name\": [\"x\"]}",
    ] {
        let resp = exchange(rig.ws_port, &post(START, None, body)).await;
        assert_eq!(resp.status, 400, "{body:?}: {}", resp.text());
        assert_eq!(resp.error(), "malformed", "{body:?}");
    }
    let mut admin = admin(&rig).await;
    assert!(
        open_names(&mut admin).await.is_empty(),
        "a refused start opened nothing"
    );
}

// Bites: a poll that answers for a body missing a field instead of refusing it.
#[tokio::test]
async fn a_poll_that_is_not_a_request_id_and_a_secret_is_malformed() {
    let rig = Rig::new().await;
    let ask = start(&rig, None).await;
    for body in [
        "not json".to_string(),
        "{}".to_string(),
        json!({ "request_id": ask.request_id }).to_string(),
        json!({ "poll_secret": ask.poll_secret }).to_string(),
        json!({ "request_id": 1, "poll_secret": 2 }).to_string(),
    ] {
        let resp = exchange(rig.ws_port, &post(POLL, None, &body)).await;
        assert_eq!(resp.status, 400, "{body}: {}", resp.text());
        assert_eq!(resp.error(), "malformed", "{body}");
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// TP1-2: expiry, the cap, the rate limits, wrong codes, deny
// ═════════════════════════════════════════════════════════════════════════════

// Bites: a request that outlives its lifetime (still pending, or still approvable), or
// an expiry answered as 404 instead of 410.
#[tokio::test]
async fn a_request_that_has_lived_its_time_answers_410_expired_and_its_code_no_longer_works() {
    let rig = Rig::with_ttl(Duration::from_millis(1_500)).await;
    let mut admin = admin(&rig).await;
    let ask = start(&rig, Some("Living Room")).await;
    let lifetime = ask.expires_at_ms - now_ms() as i64;
    assert!(
        (0..=1_600).contains(&lifetime),
        "the lifetime is the rig's: {lifetime}"
    );
    // Control: within its life it is open and listed.
    assert_eq!(poll_state(&rig, &ask).await, "pending");
    assert_eq!(open_names(&mut admin).await, ["Living Room"]);

    tokio::time::sleep(Duration::from_millis(1_800)).await;

    let resp = poll(&rig, &ask).await;
    assert_eq!(resp.status, 410, "{}", resp.text());
    assert_eq!(resp.error(), "expired");
    assert!(open_names(&mut admin).await.is_empty());
    let late = approve(&mut admin, &ask.code).await;
    assert!(!late.ok, "{late:?}");
    assert_eq!(late.error.as_deref(), Some("expired"));
    assert!(no_tv_in_the_registry(&rig));
}

// Bites: a request that has expired being answered `denied` or `not_found` rather than
// `expired` when the TV is merely late (the TV shows "ask again" only for expired).
#[tokio::test]
async fn a_request_whose_lifetime_is_nil_is_expired_the_moment_it_is_polled() {
    let rig = Rig::with_ttl(Duration::ZERO).await;
    let ask = start(&rig, None).await;
    let resp = poll(&rig, &ask).await;
    assert_eq!(resp.status, 410, "{}", resp.text());
    assert_eq!(resp.error(), "expired");
    // A wrong secret does not learn that the id once existed.
    let stranger = poll_raw(rig.ws_port, &ask.request_id, &"B".repeat(43)).await;
    assert_eq!(stranger.status, 404, "{}", stranger.text());
}

// Bites: no cap on open requests, a cap other than three, or a missing/zero Retry-After.
#[tokio::test]
async fn a_fourth_open_request_is_refused_429_with_retry_after_until_one_is_closed() {
    let rig = Rig::new().await;
    let mut admin = admin(&rig).await;
    let a = start(&rig, Some("One")).await;
    let _b = start(&rig, Some("Two")).await;
    let _c = start(&rig, Some("Three")).await;

    let refused = start_raw(rig.ws_port, &json!({ "name": "Four" })).await;
    assert_eq!(refused.status, 429, "{}", refused.text());
    assert_eq!(refused.error(), "rate_limited");
    let wait = retry_after(&refused);
    assert!(
        (290..=300).contains(&wait),
        "Retry-After is the seconds until the oldest request expires: {wait}"
    );
    assert_eq!(
        open_names(&mut admin).await,
        ["One", "Two", "Three"],
        "the refused request opened nothing"
    );

    // Closing one (approved and collected) makes room.
    assert!(approve(&mut admin, &a.code).await.ok);
    assert_eq!(poll_state(&rig, &a).await, "approved");
    let room = start_raw(rig.ws_port, &json!({ "name": "Four" })).await;
    assert_eq!(room.status, 200, "{}", room.text());
}

// Bites: no per-address limit on starts (the 21st would be taken), or a limit that
// counts only requests still open.
#[tokio::test]
async fn the_twenty_first_start_from_one_address_in_a_minute_is_429_with_retry_after() {
    let rig = Rig::new().await;
    let mut admin = admin(&rig).await;
    // Each is denied straight away, so the cap of three open never answers
    // before the per-address limit does.
    for n in 1..=20 {
        let ask = start(&rig, None).await;
        assert!(deny(&mut admin, &ask.code).await.ok, "start {n}");
    }
    let refused = start_raw(rig.ws_port, &json!({})).await;
    assert_eq!(refused.status, 429, "{}", refused.text());
    let wait = retry_after(&refused);
    assert!((1..=60).contains(&wait), "Retry-After: {wait}");
    assert!(
        open_names(&mut admin).await.is_empty(),
        "the refused start opened nothing"
    );
}

// Bites: a poll budget of twenty a minute (a TV polling about once a second would be
// refused), or no poll budget at all (the 241st would be answered).
#[tokio::test]
async fn a_tv_may_poll_two_hundred_and_forty_times_a_minute_and_the_next_is_429() {
    let rig = Rig::new().await;
    let ask = start(&rig, None).await;
    for n in 1..=240 {
        let resp = poll(&rig, &ask).await;
        assert_eq!(resp.status, 200, "poll {n}: {}", resp.text());
    }
    let refused = poll(&rig, &ask).await;
    assert_eq!(refused.status, 429, "{}", refused.text());
    assert!((1..=60).contains(&retry_after(&refused)));
    // Polling is its own budget: a start from the same address is not charged to it.
    let fresh = start_raw(rig.ws_port, &json!({})).await;
    assert_ne!(fresh.status, 429, "{}", fresh.text());
}

// Bites: five wrong codes not closing the open requests (a TV code that can be guessed
// at without limit), or closing them on the fourth.
#[tokio::test]
async fn five_wrong_approve_codes_close_every_open_request_and_the_right_code_is_then_refused() {
    let rig = Rig::new().await;
    let mut admin = admin(&rig).await;
    let a = start(&rig, Some("One")).await;
    let b = start(&rig, Some("Two")).await;
    let wrong = some_other_code(&[&a.code, &b.code]);

    for n in 1..=5 {
        let d = approve(&mut admin, &wrong).await;
        assert!(!d.ok, "attempt {n}: {d:?}");
        assert_eq!(d.error.as_deref(), Some("wrong_code"), "attempt {n}");
    }
    // Both requests are closed: the TVs are told so.
    assert_eq!(poll_state(&rig, &a).await, "denied");
    assert_eq!(poll_state(&rig, &b).await, "denied");
    assert!(open_names(&mut admin).await.is_empty());
    // The right code is no longer good for anything.
    let right = approve(&mut admin, &a.code).await;
    assert!(!right.ok, "{right:?}");
    assert_eq!(right.device_id, None);
    assert!(no_tv_in_the_registry(&rig));
}

// Bites: a lock-out that comes on the fourth wrong code.
#[tokio::test]
async fn four_wrong_codes_leave_the_right_one_working() {
    let rig = Rig::new().await;
    let mut admin = admin(&rig).await;
    let ask = start(&rig, None).await;
    let wrong = some_other_code(&[&ask.code]);
    for _ in 0..4 {
        let d = approve(&mut admin, &wrong).await;
        assert_eq!(d.error.as_deref(), Some("wrong_code"));
    }
    let right = approve(&mut admin, &ask.code).await;
    assert!(right.ok, "{right:?}");
    assert_eq!(poll_state(&rig, &ask).await, "approved");
}

// Bites: a wrong code to a phone pairing counted against TV requests (or the reverse): the
// two lock-outs must be independent.
#[tokio::test]
async fn wrong_phone_codes_do_not_lock_a_tv_request_and_wrong_tv_codes_do_not_lock_a_phone_code() {
    let rig = Rig::new().await;
    let mut admin = admin(&rig).await;

    // Five wrong codes at the door a phone uses.
    let ask = start(&rig, None).await;
    let wrong = some_other_code(&[&ask.code]);
    for _ in 0..5 {
        let (reply, _) = rig.redeem(&wrong, "Phone", DeviceKind::Iphone, false).await;
        assert!(matches!(reply, ServerMsg::PairRefused { .. }), "{reply:?}");
    }
    assert!(
        approve(&mut admin, &ask.code).await.ok,
        "the TV request survived five wrong phone codes"
    );

    // Five wrong codes at the approver, while a phone pairing is open.
    let phone = admin_pairing(&mut admin).await;
    let other = start(&rig, None).await;
    let wrong = some_other_code(&[&phone.code, &other.code]);
    for _ in 0..5 {
        assert!(!approve(&mut admin, &wrong).await.ok);
    }
    let (reply, _) = rig
        .redeem(&phone.code, "Kitchen iPad", DeviceKind::Iphone, false)
        .await;
    assert!(
        matches!(reply, ServerMsg::Paired { .. }),
        "the phone's code survived five wrong approver codes: {reply:?}"
    );
}

async fn admin_pairing(admin: &mut Conn) -> Pairing {
    admin.pair_start(None).await
}

// Bites: deny not reaching the TV, or reaching it as `pending` or an error.
#[tokio::test]
async fn a_denied_request_is_told_denied_once_and_makes_no_device() {
    let rig = Rig::new().await;
    let mut admin = admin(&rig).await;
    let ask = start(&rig, Some("Lobby")).await;
    let d = deny(&mut admin, &ask.code).await;
    assert!(d.ok, "{d:?}");
    assert_eq!(d.name.as_deref(), Some("Lobby"));
    assert_eq!(d.device_id, None, "denying makes no device");

    let resp = poll(&rig, &ask).await;
    assert_eq!(resp.status, 200, "{}", resp.text());
    assert_eq!(resp.json(), json!({ "state": "denied" }));
    // Told once; then the request is gone.
    assert_eq!(poll(&rig, &ask).await.status, 404);
    assert!(no_tv_in_the_registry(&rig));
    // And the code does not become an approval afterwards.
    assert!(!approve(&mut admin, &ask.code).await.ok);
    assert!(no_tv_in_the_registry(&rig));
}

// Bites: the approver's list showing requests that are decided, or one that is open missing.
#[tokio::test]
async fn the_approver_lists_only_the_open_requests_oldest_first_with_the_time_left() {
    let rig = Rig::new().await;
    let mut admin = admin(&rig).await;
    assert!(requests(&mut admin).await.0.is_empty());
    let a = start(&rig, Some("One")).await;
    let b = start(&rig, Some("Two")).await;
    start(&rig, Some("Three")).await;
    let (open, _) = requests(&mut admin).await;
    assert_eq!(
        open.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(),
        ["One", "Two", "Three"]
    );
    for (r, ask) in open.iter().zip([&a, &b]) {
        assert!(
            (r.expires_at_ms - ask.expires_at_ms).abs() <= 2_000,
            "the time left is the request's: {} vs {}",
            r.expires_at_ms,
            ask.expires_at_ms
        );
    }
    assert!(deny(&mut admin, &a.code).await.ok);
    assert!(approve(&mut admin, &b.code).await.ok);
    assert_eq!(open_names(&mut admin).await, ["Three"]);
}

// ═════════════════════════════════════════════════════════════════════════════
// TP1-3: only a local admin client decides; the code is never listed
// ═════════════════════════════════════════════════════════════════════════════

// Bites: the three verbs being served to a `Paired` peer (a phone approving a TV).
#[tokio::test]
async fn a_paired_device_cannot_list_approve_or_deny_a_tv_request_and_nothing_changes() {
    let rig = Rig::new().await;
    let mut admin = admin(&rig).await;
    let ask = start(&rig, Some("Lobby Display")).await;
    let phone = rig.mint_device("iPhone");
    let mut conn = rig.device(&phone.token, &[], vec![Topic::Devices]).await;

    for msg in [
        ClientMsg::DeviceTvApprove {
            request_id: "r1".into(),
            code: ask.code.clone(),
        },
        ClientMsg::DeviceTvDeny {
            request_id: "r2".into(),
            code: ask.code.clone(),
        },
        ClientMsg::DeviceTvRequests {
            request_id: "r3".into(),
        },
    ] {
        conn.send(&msg).await;
    }
    conn.sync().await;
    let frames = conn.take_all();
    assert_eq!(
        frames.iter().filter(|m| is_refusal(m)).count(),
        3,
        "each verb is refused: {frames:?}"
    );
    assert!(
        frames.iter().all(|m| !matches!(
            m,
            ServerMsg::DeviceTvApproveResp { .. } | ServerMsg::DeviceTvRequestsResp { .. }
        )),
        "a paired device was answered a TV verb: {frames:?}"
    );
    for raw in &conn.raw {
        assert!(
            !raw.contains("Lobby Display"),
            "a name reached a phone: {raw}"
        );
        assert!(
            !contains_digit_run(raw, &ask.code),
            "the code reached a phone: {raw}"
        );
    }

    // The request is untouched and no TV exists.
    assert_eq!(poll_state(&rig, &ask).await, "pending");
    assert_eq!(open_names(&mut admin).await, ["Lobby Display"]);
    assert!(no_tv_in_the_registry(&rig));
    // Control: the same code, from the local admin client, is approved.
    assert!(approve(&mut admin, &ask.code).await.ok);
}

/// A satellite on the primary's uplink, as `RawSat` in the watch rig, but one that
/// can read what the primary sends it, at admin level `full`.
struct UplinkSat {
    ws: WebSocketStream<MaybeTlsStream<TcpStream>>,
    /// Every `msg` the primary sent, in order.
    seen: Vec<Value>,
}

impl UplinkSat {
    async fn connect(primary: &Rig, name: &str) -> UplinkSat {
        let r = primary
            .registry
            .redeem_with_egress(
                name,
                DeviceKind::Satellite,
                Some(SatelliteAdmin::Full),
                Some(Egress::Work),
                None,
            )
            .expect("a satellite record");
        let mut req = format!("ws://127.0.0.1:{}", primary.ws_port)
            .into_client_request()
            .unwrap();
        req.headers_mut().insert(
            "Authorization",
            HeaderValue::from_str(&format!("Bearer {}", r.token)).unwrap(),
        );
        let (ws, _) = tokio_tungstenite::connect_async(req)
            .await
            .expect("the upgrade");
        let mut sat = UplinkSat {
            ws,
            seen: Vec::new(),
        };
        sat.send_value(
            serde_json::to_value(UplinkFrame::Client {
                msg: ClientMsg::Hello {
                    capabilities: vec![],
                    client_id: format!("raw-{name}"),
                    protocol_version: PROTOCOL_VERSION,
                    client_kind: None,
                    client_build: None,
                    role: Some(nostromo::ipc::protocol::HelloRole::Satellite {
                        host: name.to_string(),
                        egress: Egress::Work,
                    }),
                },
            })
            .unwrap(),
        )
        .await;
        sat.read_until(|m| m["type"] == "welcome").await;
        sat.send_msg(&Conn::subscribe(vec![Topic::Devices])).await;
        let host = name.to_string();
        Rig::wait_until("the satellite to be admitted", || {
            primary.hub.router().is_connected(&host)
        })
        .await;
        sat.sync().await;
        sat
    }

    async fn send_value(&mut self, frame: Value) {
        self.ws
            .send(Message::Text(frame.to_string()))
            .await
            .expect("send an uplink frame");
    }

    async fn send_msg(&mut self, msg: &ClientMsg) {
        let frame = serde_json::to_value(UplinkFrame::Client { msg: msg.clone() }).unwrap();
        self.send_value(frame).await;
    }

    /// A verb with an extra `origin`, as a satellite relays a client's request.
    async fn send_msg_with_origin(&mut self, msg: &ClientMsg, origin: &str) {
        let mut frame = serde_json::to_value(UplinkFrame::Client { msg: msg.clone() }).unwrap();
        frame["msg"]["origin"] = json!(origin);
        self.send_value(frame).await;
    }

    /// Read frames, keeping the `msg` of each, until `pred` accepts one.
    async fn read_until(&mut self, pred: impl Fn(&Value) -> bool) {
        loop {
            let item = tokio::time::timeout(READ_TIMEOUT, self.ws.next())
                .await
                .expect("timed out reading the uplink");
            match item {
                Some(Ok(Message::Text(t))) => {
                    let v: Value = serde_json::from_str(&t).unwrap();
                    let msg = v["msg"].clone();
                    self.seen.push(msg.clone());
                    if pred(&msg) {
                        return;
                    }
                }
                Some(Ok(_)) => {}
                other => panic!("the uplink ended: {other:?}"),
            }
        }
    }

    /// A round trip that always has an answer at every level (a revoke of a device
    /// that does not exist): everything this satellite sent before it has been
    /// handled, and everything the primary sent back is in `seen`.
    async fn sync(&mut self) {
        let rid = request_id();
        self.send_msg(&ClientMsg::DeviceRevoke {
            request_id: rid.clone(),
            device: format!("no-such-device-{rid}"),
        })
        .await;
        self.read_until(|m| m["request_id"] == json!(rid)).await;
    }
}

fn tag_of(msg: &ServerMsg) -> String {
    serde_json::to_value(msg).unwrap()["type"]
        .as_str()
        .unwrap()
        .to_string()
}

fn approve_resp_tag() -> String {
    tag_of(&ServerMsg::DeviceTvApproveResp {
        request_id: String::new(),
        ok: false,
        device_id: None,
        name: None,
        error: None,
    })
}

fn requests_resp_tag() -> String {
    tag_of(&ServerMsg::DeviceTvRequestsResp {
        request_id: String::new(),
        requests: vec![],
    })
}

fn changed_tag() -> String {
    tag_of(&ServerMsg::DeviceTvRequestsChanged {})
}

// Bites: the satellite arm of the device-admin dispatcher serving the TV verbs (at any level,
// `full` included), or `origin` making a relayed approval count.
#[tokio::test]
async fn a_satellite_uplink_cannot_list_approve_or_deny_a_tv_request_even_at_full_with_an_origin() {
    let rig = Rig::new().await;
    let mut admin = admin(&rig).await;
    let ask = start(&rig, Some("Lobby Display")).await;
    let mut sat = UplinkSat::connect(&rig, "tokyo").await;

    let verbs = [
        ClientMsg::DeviceTvApprove {
            request_id: "r1".into(),
            code: ask.code.clone(),
        },
        ClientMsg::DeviceTvDeny {
            request_id: "r2".into(),
            code: ask.code.clone(),
        },
        ClientMsg::DeviceTvRequests {
            request_id: "r3".into(),
        },
    ];
    for msg in &verbs {
        sat.send_msg(msg).await;
        sat.send_msg_with_origin(msg, "client-a").await;
    }
    sat.sync().await;

    let (approve_tag, requests_tag) = (approve_resp_tag(), requests_resp_tag());
    for msg in &sat.seen {
        let ty = msg["type"].as_str().unwrap_or_default();
        assert!(
            ty != approve_tag && ty != requests_tag,
            "a satellite was answered a TV verb: {msg}"
        );
        let text = msg.to_string();
        assert!(!text.contains("Lobby Display"), "{text}");
        assert!(!contains_digit_run(&text, &ask.code), "{text}");
    }

    // Nothing changed.
    assert_eq!(poll_state(&rig, &ask).await, "pending");
    assert_eq!(open_names(&mut admin).await, ["Lobby Display"]);
    assert!(no_tv_in_the_registry(&rig));
    // Control: the same satellite is a real, connected one that may use its verbs.
    sat.send_msg(&ClientMsg::DeviceList {
        request_id: "r4".into(),
    })
    .await;
    sat.read_until(|m| m["type"] == "devices").await;
}

// Bites: the broadcast reaching a paired device or a satellite (it is for local admin clients).
#[tokio::test]
async fn a_request_opening_is_broadcast_to_local_admin_clients_and_not_to_a_phone_or_a_satellite() {
    let rig = Rig::new().await;
    let mut admin = admin(&rig).await;
    let phone = rig.mint_device("iPhone");
    let mut conn = rig.device(&phone.token, &[], vec![Topic::Devices]).await;
    let mut sat = UplinkSat::connect(&rig, "tokyo").await;

    let ask = start(&rig, Some("Lobby Display")).await;
    admin
        .next_matching("the change", |m| {
            matches!(m, ServerMsg::DeviceTvRequestsChanged {})
        })
        .await;
    assert!(deny(&mut admin, &ask.code).await.ok);

    conn.sync().await;
    sat.sync().await;
    assert!(
        conn.take_all()
            .iter()
            .all(|m| !matches!(m, ServerMsg::DeviceTvRequestsChanged {})),
        "a paired device heard about TV requests"
    );
    let tag = changed_tag();
    assert!(
        sat.seen.iter().all(|m| m["type"] != json!(tag)),
        "a satellite heard about TV requests: {:?}",
        sat.seen
    );
}

// Bites: the listing carrying the code (or the poll secret) in any field, in any form.
#[tokio::test]
async fn the_list_of_open_requests_never_contains_a_code_or_a_poll_secret() {
    let rig = Rig::new().await;
    let mut admin = admin(&rig).await;
    let a = start(&rig, Some("One")).await;
    let b = start(&rig, Some("Two")).await;
    let (open, raw) = requests(&mut admin).await;
    assert_eq!(open.len(), 2);
    for ask in [&a, &b] {
        assert!(
            !contains_digit_run(&raw, &ask.code),
            "a code is in the listing: {raw}"
        );
        assert!(!raw.contains(&ask.poll_secret), "{raw}");
        assert!(!raw.contains(&token_hash(&ask.poll_secret)), "{raw}");
    }
    // The JSON has exactly the fields the contract names.
    let frame: Value = serde_json::from_str(&raw).unwrap();
    for r in frame["requests"].as_array().unwrap() {
        let mut keys: Vec<&str> = r.as_object().unwrap().keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(keys, ["expires_at_ms", "name", "pairing_id"], "{r}");
    }
    // And no other frame the approver's connection got carries a code either.
    for raw in &admin.raw {
        assert!(!contains_digit_run(raw, &a.code), "{raw}");
        assert!(!contains_digit_run(raw, &b.code), "{raw}");
    }
}

// Bites: no broadcast on open/decide/expire, or a broadcast to clients that did not ask for `devices`.
#[tokio::test]
async fn a_local_admin_client_is_told_when_a_request_opens_is_decided_or_expires() {
    let rig = Rig::with_ttl(Duration::from_millis(1_500)).await;
    let mut admin = admin(&rig).await;
    let mut unsubscribed = rig.unix(vec![], false).await;
    let changed = |m: &ServerMsg| matches!(m, ServerMsg::DeviceTvRequestsChanged {});

    // Opens.
    admin.sync().await;
    admin.take_all();
    let first = start(&rig, Some("One")).await;
    admin.next_matching("a change on open", changed).await;

    // Approved.
    admin.sync().await;
    admin.take_all();
    assert!(approve(&mut admin, &first.code).await.ok);
    admin.next_matching("a change on approve", changed).await;
    poll(&rig, &first).await;

    // Denied.
    let second = start(&rig, Some("Two")).await;
    admin
        .next_matching("a change on the second open", changed)
        .await;
    admin.sync().await;
    admin.take_all();
    assert!(deny(&mut admin, &second.code).await.ok);
    admin.next_matching("a change on deny", changed).await;
    poll(&rig, &second).await;

    // Expires on its own, with nobody asking.
    let third = start(&rig, Some("Three")).await;
    admin
        .next_matching("a change on the third open", changed)
        .await;
    admin.sync().await;
    assert!(
        admin.take_all().iter().all(|m| !changed(m)),
        "a change nobody caused"
    );
    admin.next_matching("a change on expiry", changed).await;
    assert_eq!(poll(&rig, &third).await.status, 410);

    // A client that did not subscribe to `devices` heard none of it.
    unsubscribed.sync().await;
    assert!(unsubscribed.take_all().iter().all(|m| !changed(m)));
}

// ═════════════════════════════════════════════════════════════════════════════
// TP1-4: a TV is View and cannot be raised
// ═════════════════════════════════════════════════════════════════════════════

// Bites: `can_hold_act` true for an Apple TV (the raise would open an offer).
#[tokio::test]
async fn raising_a_paired_tv_to_act_is_refused_by_the_cli_path_and_the_registry_and_it_stays_view()
{
    let rig = Rig::new().await;
    let mut admin = admin(&rig).await;
    let tv = pair_tv(&rig, &mut admin, Some("Living Room")).await;

    // The verb behind `nostromo device act`, by id and by name.
    for selector in [tv.device_id.as_str(), "Living Room"] {
        // The approval's own broadcast of the list is not the answer to the raise.
        admin.sync().await;
        admin.take_all();
        let rid = request_id();
        admin
            .send(&ClientMsg::DeviceSetTier {
                request_id: rid.clone(),
                device: selector.to_string(),
                tier: ActTierChange::Act,
            })
            .await;
        let reply = admin
            .next_matching("the answer to the raise", |m| {
                matches!(m, ServerMsg::DeviceAdminError { request_id, .. } if *request_id == rid)
                    || matches!(m, ServerMsg::Devices { .. })
            })
            .await;
        match reply {
            ServerMsg::DeviceAdminError { reason, .. } => {
                assert_eq!(reason, "not_a_device", "by {selector}")
            }
            other => panic!("the raise was taken: {other:?}"),
        }
    }
    // The registry, directly.
    assert_eq!(
        rig.registry
            .raise_act(&tv.device_id, std::time::Instant::now())
            .map(|_| ()),
        Err(ActGrantError::NotADevice)
    );
    assert_eq!(
        rig.registry
            .raise_act("Living Room", std::time::Instant::now())
            .map(|_| ()),
        Err(ActGrantError::NotADevice)
    );
    let listed = tvs(&rig).into_iter().next().unwrap();
    assert_eq!(listed.tier, Some(ActTier::Watch));
    assert_eq!(
        rig.registry
            .act_tier(&tv.device_id, std::time::Instant::now())
            .0,
        ActTier::Watch
    );
    // The CLI says so rather than offering a key to confirm.
    assert_eq!(
        device_cli::admin_error_text("not_a_device"),
        "Only a paired phone, iPad or Apple Watch can hold Act."
    );
}

// Bites: the tier of an Apple TV being read from the record's grant instead of fixed at View.
#[tokio::test]
async fn an_act_grant_written_into_a_tvs_record_by_hand_is_ignored() {
    let rig = Rig::new().await;
    let mut admin = admin(&rig).await;
    let tv = pair_tv(&rig, &mut admin, Some("Living Room")).await;
    let phone = act_phone(&rig, "iPhone");

    let mut file: Value =
        serde_json::from_str(&std::fs::read_to_string(&rig.registry_path).unwrap()).unwrap();
    let key = DeviceKey::new();
    for rec in file["devices"].as_array_mut().unwrap() {
        if rec["id"] == json!(tv.device_id) {
            rec["act"] = json!({
                "public_key": key.public_b64(),
                "key_id": key.key_id(),
                "granted_at": "2026-01-01T00:00:00Z",
            });
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let edited = dir.path().join("devices.json");
    std::fs::write(&edited, serde_json::to_vec(&file).unwrap()).unwrap();

    let reg = DeviceRegistry::load(&edited).expect("the edited registry loads");
    let (devices, _) = reg.summaries(|_| false);
    let listed = devices.iter().find(|d| d.id == tv.device_id).unwrap();
    assert_eq!(listed.kind, DeviceKind::AppleTv);
    assert_eq!(listed.tier, Some(ActTier::Watch), "still View");
    assert_eq!(
        reg.act_tier(&tv.device_id, std::time::Instant::now()).0,
        ActTier::Watch
    );
    assert!(
        reg.act_roster().iter().all(|e| e.device_id != tv.device_id),
        "a TV is never on the Act roster"
    );
    // Control: the phone that really holds Act is the same registry's Act device.
    assert_eq!(
        rig.registry
            .act_tier(&phone.minted.device_id, std::time::Instant::now())
            .0,
        ActTier::Act
    );
}

// ═════════════════════════════════════════════════════════════════════════════
// TP1-5: what a TV's token buys, and what other tokens do on the TV's routes
// ═════════════════════════════════════════════════════════════════════════════

// Bites: admitting a TV token on the WebSocket listener (a live session for a read-only kind).
#[tokio::test]
async fn a_tv_token_is_unauthorized_not_paired_on_the_websocket_and_the_socket_closes() {
    let rig = Rig::new().await;
    let mut admin = admin(&rig).await;
    let tv = pair_tv(&rig, &mut admin, None).await;
    let mut ws = rig.device_raw(&tv.token).await;
    assert_eq!(ws.expect_close().await, Some(CLOSE_UNAUTHORIZED));
    let frames = ws.take_all();
    assert!(
        matches!(frames.as_slice(), [ServerMsg::Unauthorized { reason }] if reason == "not_paired"),
        "{frames:?}"
    );
}

// Bites: a TV token being served on a watch route, or on the voice summary.
#[tokio::test]
async fn a_tv_token_is_refused_on_every_watch_route_and_on_the_voice_summary() {
    let rig = Rig::new().await;
    let mut admin = admin(&rig).await;
    let tv = pair_tv(&rig, &mut admin, None).await;
    for path in ["/v1/watch/snapshot", "/v1/watch/attach", "/v1/watch/act"] {
        let resp = exchange(rig.ws_port, &post(path, Some(&tv.token), "{}")).await;
        assert_eq!(resp.status, 403, "{path}: {}", resp.text());
        assert_eq!(resp.error(), "not_a_watch", "{path}");
    }
    let resp = exchange(
        rig.ws_port,
        &post("/v1/voice/summary", Some(&tv.token), "{}"),
    )
    .await;
    assert_eq!(resp.status, 403, "{}", resp.text());
    assert_eq!(resp.error(), "not_a_phone");
    // Control: it is the route and not the token that refused: the TV's own route serves it.
    assert_eq!(unpair_would_serve(&rig, &tv).await, 200);
}

/// The status the TV's own route gives its token (this unpairs it: call last).
async fn unpair_would_serve(rig: &Rig, tv: &PairedTv) -> u16 {
    unpair(rig.ws_port, &tv.token).await.status
}

// Bites: the TV route accepting any valid token (a phone or watch unpairing a TV's route),
// or the 403 being something other than `not_a_tv`.
#[tokio::test]
async fn a_phone_a_watch_or_a_satellite_token_on_the_tv_route_is_403_not_a_tv_and_changes_nothing()
{
    let rig = Rig::new().await;
    let phone = rig.mint_device("iPhone");
    let watch_token = mint_watch(&rig, "Watch");
    let sat = rig
        .registry
        .redeem(
            "Tokyo",
            DeviceKind::Satellite,
            Some(SatelliteAdmin::RevokeOnly),
            None,
        )
        .unwrap();
    let ipad = rig
        .registry
        .redeem("iPad", DeviceKind::Ipad, None, None)
        .unwrap();
    for (what, token) in [
        ("phone", phone.token.as_str()),
        ("watch", watch_token.token.as_str()),
        ("satellite", sat.token.as_str()),
        ("ipad", ipad.token.as_str()),
    ] {
        let resp = unpair(rig.ws_port, token).await;
        assert_eq!(resp.status, 403, "{what}: {}", resp.text());
        assert_eq!(resp.error(), "not_a_tv", "{what}");
    }
    // Nobody was revoked by it.
    let (devices, hosts) = rig.registry.summaries(|_| false);
    assert!(devices
        .iter()
        .chain(hosts.iter())
        .all(|d| d.revoked_at.is_none()));
    // No token at all, and a token nobody issued.
    let resp = exchange(rig.ws_port, &post(UNPAIR, None, "{}")).await;
    assert_eq!((resp.status, resp.error().as_str()), (401, "unknown"));
    let resp = unpair(rig.ws_port, "not-a-token-this-server-ever-issued").await;
    assert_eq!((resp.status, resp.error().as_str()), (401, "unknown"));
}

// Bites: an unknown or near-miss TV path being served (the wall itself is `tests/tv_wall.rs`).
#[tokio::test]
async fn an_unknown_tv_path_answers_404_with_or_without_a_token() {
    let rig = Rig::new().await;
    let mut admin = admin(&rig).await;
    let tv = pair_tv(&rig, &mut admin, None).await;
    let phone = rig.mint_device("iPhone");
    for path in [
        "/v1/tv/wall/",
        "/v1/tv/",
        "/v1/tv/pair",
        "/v1/tv/other",
        "/v1/tv/pair/start/",
    ] {
        for token in [Some(tv.token.as_str()), Some(phone.token.as_str()), None] {
            let resp = exchange(rig.ws_port, &post(path, token, "{}")).await;
            assert_eq!(resp.status, 404, "{path} {token:?}: {}", resp.text());
            assert_eq!(resp.error(), "not_found", "{path}");
        }
    }
    // The 404 did not spend the TV's token.
    assert_eq!(unpair_would_serve(&rig, &tv).await, 200);
}

// Bites: any of these verbs being allowed to an Apple TV by the kind gate (default-deny).
#[test]
fn the_kind_gate_refuses_an_apple_tv_every_verb_that_acts_or_administers() {
    let proof = || ActProof {
        action_id: "a".into(),
        created_at_ms: 0,
        sig: "s".into(),
    };
    let refused: Vec<(&str, ClientMsg)> = vec![
        (
            "decision_answer",
            ClientMsg::DecisionAnswer {
                request_id: "r".into(),
                choice_id: None,
                operator_nonce: None,
            },
        ),
        (
            "mother_action",
            ClientMsg::MotherAction {
                job_id: "j".into(),
                action: MotherActionKind::Cancel,
            },
        ),
        (
            "perri_action",
            ClientMsg::PerriAction {
                action: "clear".into(),
                pr_number: None,
                repo: None,
                tag: None,
            },
        ),
        (
            "session_interrupt",
            ClientMsg::SessionInterrupt { tag: "x1".into() },
        ),
        (
            "session_control",
            ClientMsg::SessionControl {
                tag: "x1".into(),
                action: SessionAction::Stop,
            },
        ),
        (
            "session_attach",
            ClientMsg::SessionAttach {
                tag: "x1".into(),
                host: None,
                approval_cards: false,
            },
        ),
        (
            "session_send",
            ClientMsg::SessionSend {
                tag: "x1".into(),
                text: "t".into(),
                images: vec![],
                client_ref: None,
            },
        ),
        (
            "session_answer_permission",
            ClientMsg::SessionAnswerPermission {
                tag: "x1".into(),
                request_id: "r".into(),
                decision: PermissionDecision::Allow,
            },
        ),
        (
            "device_act_send",
            ClientMsg::DeviceActSend {
                host: "h".into(),
                tag: "t".into(),
                text: "x".into(),
                proof: proof(),
                images: vec![],
            },
        ),
        (
            "device_act_stop",
            ClientMsg::DeviceActStop {
                host: "h".into(),
                tag: "t".into(),
                turn_id: None,
                proof: proof(),
            },
        ),
        (
            "device_act_pair_watch",
            ClientMsg::DeviceActPairWatch {
                nonce: "n".repeat(22),
                proof: proof(),
            },
        ),
        (
            "device_act_confirm",
            ClientMsg::DeviceActConfirm {
                grant_id: "g".into(),
                public_key: "k".into(),
                signature: "s".into(),
            },
        ),
        (
            "device_pair_start",
            ClientMsg::DevicePairStart {
                request_id: "r".into(),
                name_hint: None,
                satellite: None,
                admin: None,
                egress: None,
                origin: None,
            },
        ),
        (
            "device_pair_cancel",
            ClientMsg::DevicePairCancel {
                request_id: "r".into(),
                pairing_id: "p".into(),
                origin: None,
            },
        ),
        (
            "device_list",
            ClientMsg::DeviceList {
                request_id: "r".into(),
            },
        ),
        (
            "device_revoke",
            ClientMsg::DeviceRevoke {
                request_id: "r".into(),
                device: "d".into(),
            },
        ),
        (
            "device_set_admin",
            ClientMsg::DeviceSetAdmin {
                request_id: "r".into(),
                host: "h".into(),
                admin: SatelliteAdmin::Full,
            },
        ),
        (
            "device_set_tier",
            ClientMsg::DeviceSetTier {
                request_id: "r".into(),
                device: "d".into(),
                tier: ActTierChange::Act,
            },
        ),
        (
            "device_rotate_token",
            ClientMsg::DeviceRotateToken {
                request_id: "r".into(),
                code: "123456".into(),
                proof: None,
            },
        ),
        (
            "pair",
            ClientMsg::Pair {
                code: "123456".into(),
                name: "x".into(),
                kind: DeviceKind::Iphone,
                replace: false,
            },
        ),
        (
            "device_tv_requests",
            ClientMsg::DeviceTvRequests {
                request_id: "r".into(),
            },
        ),
        (
            "device_tv_approve",
            ClientMsg::DeviceTvApprove {
                request_id: "r".into(),
                code: "123456".into(),
            },
        ),
        (
            "device_tv_deny",
            ClientMsg::DeviceTvDeny {
                request_id: "r".into(),
                code: "123456".into(),
            },
        ),
    ];
    for (name, msg) in &refused {
        assert!(
            !kind_allows(DeviceKind::AppleTv, msg),
            "an Apple TV was allowed {name}"
        );
        // Control: a phone is refused nothing by the kind gate, so the refusal is the TV's.
        assert!(
            kind_allows(DeviceKind::Iphone, msg),
            "a phone was refused {name}"
        );
    }
    // The read-only things it may do.
    for msg in [
        ClientMsg::Ping,
        ClientMsg::DeviceUnpairSelf,
        ClientMsg::SessionList { host: None },
        ClientMsg::FocusList { host: None },
    ] {
        assert!(kind_allows(DeviceKind::AppleTv, &msg), "{msg:?}");
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// TP1-6: a code opens only the door it was made for
// ═════════════════════════════════════════════════════════════════════════════

// Bites: `take`/`check` finding a TV request (a TV code redeemable as a phone, iPad, watch,
// satellite or TV by `Pair`, probed by `PairCheck`, or redeemed at `/v1/watch/pair`).
#[tokio::test]
async fn a_tv_code_is_redeemable_by_the_approver_alone_never_by_pair_paircheck_or_the_watch_route()
{
    let rig = Rig::new().await;
    let mut admin = admin(&rig).await;
    let ask = start(&rig, Some("Lobby")).await;

    for kind in [
        DeviceKind::Iphone,
        DeviceKind::Ipad,
        DeviceKind::Watch,
        DeviceKind::Satellite,
        DeviceKind::AppleTv,
    ] {
        let (reply, _) = rig.redeem(&ask.code, "Intruder", kind, false).await;
        match reply {
            ServerMsg::PairRefused { reason } => {
                assert_eq!(reason, PairRefusedReason::Invalid, "{kind:?}")
            }
            other => panic!("a {kind:?} pair redeemed a TV code: {other:?}"),
        }
    }
    let mut sock = rig.pairing_socket().await;
    match sock.pair_check(&ask.code, None).await {
        ServerMsg::PairRefused { reason } => assert_eq!(reason, PairRefusedReason::Invalid),
        other => panic!("a PairCheck found the TV code: {other:?}"),
    }
    let resp = http_pair(rig.ws_port, &ask.code, "Intruder").await;
    assert_eq!(resp.status, 400, "{}", resp.text());
    assert_eq!(resp.error(), "invalid");

    assert!(
        rig.registry.summaries(|_| false).0.is_empty(),
        "no door but the approver's made a device"
    );
    // None of that used the code up or counted against the request: the approver still can.
    assert_eq!(poll_state(&rig, &ask).await, "pending");
    let d = approve(&mut admin, &ask.code).await;
    assert!(d.ok, "{d:?}");
    assert_eq!(tvs(&rig).len(), 1);
}

// Bites: a phone, watch-for-phone or satellite code being approvable as a TV, or being
// spent by the attempt.
#[tokio::test]
async fn a_phone_a_watch_and_a_satellite_code_are_not_approvable_as_a_tv_and_stay_good_for_their_own(
) {
    let rig = Rig::new().await;
    let mut admin = admin(&rig).await;

    // None open: the approver is told there is nothing to approve.
    let phone_pairing = admin.pair_start(Some("Kitchen")).await;
    let d = approve(&mut admin, &phone_pairing.code).await;
    assert!(!d.ok, "{d:?}");
    assert_eq!(d.error.as_deref(), Some("not_found"));
    assert_eq!(d.device_id, None);

    // The code a phone minted for a watch.
    let act = act_phone(&rig, "Act iPhone");
    let mut conn = rig.device(&act.minted.token, &[], vec![]).await;
    let watch_code = get_code(&mut conn, &act).await;
    assert!(!approve(&mut admin, &watch_code.code).await.ok);

    // A satellite's enrolment code.
    let enrol = admin
        .pair_start_as(None, Some("Tokyo"), Some(SatelliteAdmin::RevokeOnly))
        .await;
    assert!(!approve(&mut admin, &enrol.code).await.ok);

    // And with a real TV request open, they are plain wrong codes.
    let ask = start(&rig, None).await;
    for code in [&phone_pairing.code, &watch_code.code, &enrol.code] {
        let d = approve(&mut admin, code).await;
        assert!(!d.ok, "{d:?}");
        assert_eq!(d.error.as_deref(), Some("wrong_code"));
    }
    assert!(
        no_tv_in_the_registry(&rig),
        "no TV was made from another kind's code"
    );

    // The attempts spent none of them.
    let (reply, _) = rig
        .redeem(&phone_pairing.code, "Kitchen", DeviceKind::Iphone, false)
        .await;
    assert!(matches!(reply, ServerMsg::Paired { .. }), "{reply:?}");
    assert_eq!(
        http_pair(rig.ws_port, &watch_code.code, "Watch")
            .await
            .status,
        200
    );
    let (reply, _) = rig
        .redeem(&enrol.code, "Tokyo", DeviceKind::Satellite, false)
        .await;
    assert!(matches!(reply, ServerMsg::Paired { .. }), "{reply:?}");
    // Three wrong codes in; the TV request is not yet locked.
    assert!(approve(&mut admin, &ask.code).await.ok);
}

// Bites: the re-pair proof matching an Apple TV's token (the proof matcher admitting every kind
// that has a transport), which would let a phone pairing "replace" and revoke a TV.
#[tokio::test]
async fn a_tv_token_cannot_prove_a_re_pair_and_a_phone_pairing_never_replaces_a_tv() {
    let rig = Rig::new().await;
    let mut admin = admin(&rig).await;
    let tv = pair_tv(&rig, &mut admin, Some("Living Room")).await;
    let phone = rig.pair_phone(&mut admin, "iPhone").await;
    let knows = |reply: &ServerMsg| match reply {
        ServerMsg::PairOffer { knows_device, .. } => *knows_device,
        other => panic!("expected a PairOffer: {other:?}"),
    };

    // Control: a phone's own token proves it is that phone again.
    let pairing = admin.pair_start(None).await;
    let mut sock = rig.pairing_socket().await;
    let challenge = sock.challenge_for(&pairing.code).await;
    let proof = proof_for(&phone.token, &challenge, &pairing.code);
    assert_eq!(
        knows(&sock.pair_check(&pairing.code, Some(&proof)).await),
        Some(true)
    );

    // The TV's token proves nothing.
    let pairing = admin.pair_start(None).await;
    let mut sock = rig.pairing_socket().await;
    let challenge = sock.challenge_for(&pairing.code).await;
    let proof = proof_for(&tv.token, &challenge, &pairing.code);
    assert_eq!(
        knows(&sock.pair_check(&pairing.code, Some(&proof)).await),
        Some(false),
        "a TV's token was recognised as a phone's"
    );
    sock.send(&ClientMsg::Pair {
        code: pairing.code.clone(),
        name: "New phone".into(),
        kind: DeviceKind::Iphone,
        replace: true,
    })
    .await;
    match sock
        .next_matching("Paired", |m| matches!(m, ServerMsg::Paired { .. }))
        .await
    {
        ServerMsg::Paired { replaced, .. } => assert!(!replaced, "a phone replaced a TV"),
        _ => unreachable!(),
    }
    let record = tvs(&rig).into_iter().next().unwrap();
    assert!(record.revoked_at.is_none(), "the TV was revoked");
    assert_eq!(unpair(rig.ws_port, &tv.token).await.status, 200);
}

// ═════════════════════════════════════════════════════════════════════════════
// TP1-7: unpairing and revoking
// ═════════════════════════════════════════════════════════════════════════════

// Bites: the unpair route not revoking the record, or recording another revoker than the device.
#[tokio::test]
async fn a_tv_that_unpairs_itself_is_revoked_by_the_device_and_its_token_is_then_401_revoked() {
    let rig = Rig::new().await;
    let mut admin = admin(&rig).await;
    let tv = pair_tv(&rig, &mut admin, Some("Living Room")).await;
    let other = pair_tv(&rig, &mut admin, Some("Den")).await;

    let resp = unpair(rig.ws_port, &tv.token).await;
    assert_eq!(resp.status, 200, "{}", resp.text());
    assert_eq!(resp.json(), json!({}));

    let (devices, _) = rig.registry.summaries(|_| false);
    let record = devices.iter().find(|d| d.id == tv.device_id).unwrap();
    assert!(record.revoked_at.is_some());
    assert_eq!(record.revoked_by, Some(RevokedBy::Device));
    let again = unpair(rig.ws_port, &tv.token).await;
    assert_eq!(again.status, 401, "{}", again.text());
    assert_eq!(again.error(), "revoked");
    // The other TV is not touched.
    let other_record = devices.iter().find(|d| d.id == other.device_id).unwrap();
    assert!(other_record.revoked_at.is_none());
    assert_eq!(unpair(rig.ws_port, &other.token).await.status, 200);
}

// Bites: a revoke that leaves the TV's token working (the TV would keep polling a wall).
#[tokio::test]
async fn revoking_a_tv_from_the_admin_verb_makes_its_next_request_401_revoked() {
    let rig = Rig::new().await;
    let mut admin = admin(&rig).await;
    let tv = pair_tv(&rig, &mut admin, Some("Living Room")).await;
    let keep = pair_tv(&rig, &mut admin, Some("Den")).await;

    match admin.revoke(&tv.device_id).await {
        ServerMsg::DeviceRevoked { device_id, .. } => assert_eq!(device_id, tv.device_id),
        other => panic!("{other:?}"),
    }
    let resp = unpair(rig.ws_port, &tv.token).await;
    assert_eq!(resp.status, 401, "{}", resp.text());
    assert_eq!(resp.error(), "revoked");
    let (devices, _) = rig.registry.summaries(|_| false);
    let record = devices.iter().find(|d| d.id == tv.device_id).unwrap();
    assert_eq!(record.revoked_by, Some(RevokedBy::Operator));
    // By name, too, and only that TV.
    match admin.revoke("Den").await {
        ServerMsg::DeviceRevoked { device_id, .. } => assert_eq!(device_id, keep.device_id),
        other => panic!("{other:?}"),
    }
    assert_eq!(unpair(rig.ws_port, &keep.token).await.error(), "revoked");
}

// Bites: unpair accepting a body that is not an object (the route reading its body leniently).
#[tokio::test]
async fn unpair_takes_an_empty_object_and_refuses_anything_else_as_malformed() {
    let rig = Rig::new().await;
    let mut admin = admin(&rig).await;
    let tv = pair_tv(&rig, &mut admin, None).await;
    for body in ["not json", "[]", "\"x\"", ""] {
        let resp = exchange(rig.ws_port, &post(UNPAIR, Some(&tv.token), body)).await;
        assert_eq!(resp.status, 400, "{body:?}: {}", resp.text());
        assert_eq!(resp.error(), "malformed", "{body:?}");
    }
    let (devices, _) = rig.registry.summaries(|_| false);
    assert!(
        devices.iter().all(|d| d.revoked_at.is_none()),
        "a refused unpair revoked it"
    );
    assert_eq!(unpair(rig.ws_port, &tv.token).await.status, 200);
}

// ═════════════════════════════════════════════════════════════════════════════
// the HTTP surface
// ═════════════════════════════════════════════════════════════════════════════

fn tv_json_request(path: &str, extra: &[&str], body: &str) -> Vec<u8> {
    let length = format!("Content-Length: {}", body.len());
    let mut lines = vec!["Host: x", "Content-Type: application/json", length.as_str()];
    lines.extend_from_slice(extra);
    request_with("POST", path, &lines, body)
}

// Bites: the Origin check missing from the TV routes (a web page could pair or poll a TV).
#[tokio::test]
async fn any_origin_header_on_a_tv_route_is_403_origin_and_opens_nothing() {
    let rig = Rig::new().await;
    let mut admin = admin(&rig).await;
    let tv = pair_tv(&rig, &mut admin, None).await;
    let ask = start(&rig, Some("Lobby")).await;
    let origin = "Origin: http://evil.example";
    let poll_body =
        json!({ "request_id": ask.request_id, "poll_secret": ask.poll_secret }).to_string();
    let auth = format!("Authorization: Bearer {}", tv.token);
    for (path, body, extra) in [
        (START, "{}".to_string(), vec![origin]),
        (POLL, poll_body, vec![origin]),
        (UNPAIR, "{}".to_string(), vec![origin, auth.as_str()]),
    ] {
        let resp = exchange(rig.ws_port, &tv_json_request(path, &extra, &body)).await;
        assert_eq!(resp.status, 403, "{path}: {}", resp.text());
        assert_eq!(resp.error(), "origin", "{path}");
    }
    assert_eq!(
        open_names(&mut admin).await,
        ["Lobby"],
        "only the real start opened one"
    );
    // Control: without the header the unpair is served, so it was the header that refused it.
    assert_eq!(unpair(rig.ws_port, &tv.token).await.status, 200);
}

// Bites: a TV route answering a method other than POST.
#[tokio::test]
async fn every_method_but_post_is_405_with_an_allow_header_on_the_tv_routes() {
    let rig = Rig::new().await;
    for path in [START, POLL, UNPAIR] {
        for method in ["GET", "PUT", "DELETE", "PATCH", "OPTIONS"] {
            let resp = exchange(rig.ws_port, &request_with(method, path, &["Host: x"], "")).await;
            assert_eq!(resp.status, 405, "{method} {path}: {}", resp.text());
            assert_eq!(resp.header("Allow"), Some("POST"), "{method} {path}");
            assert_eq!(resp.error(), "method_not_allowed");
        }
    }
}

// Bites: the body framing rules (length required, JSON only, bounded) not applying to the TV routes.
#[tokio::test]
async fn the_tv_routes_require_a_length_a_json_type_and_a_body_within_64_kib() {
    let rig = Rig::new().await;
    for path in [START, POLL] {
        let resp = exchange(
            rig.ws_port,
            &request_with(
                "POST",
                path,
                &["Host: x", "Content-Type: application/json"],
                "{}",
            ),
        )
        .await;
        assert_eq!(resp.status, 411, "{path}: {}", resp.text());
        assert_eq!(resp.error(), "length_required");

        for content_type in [
            "Content-Type: text/plain",
            "Content-Type: application/jsonx",
        ] {
            let resp = exchange(
                rig.ws_port,
                &request_with(
                    "POST",
                    path,
                    &["Host: x", content_type, "Content-Length: 2"],
                    "{}",
                ),
            )
            .await;
            assert_eq!(resp.status, 415, "{path} {content_type}: {}", resp.text());
        }
        let resp = exchange(
            rig.ws_port,
            &request_with(
                "POST",
                path,
                &[
                    "Host: x",
                    "Content-Type: application/json",
                    "Content-Length: 70000",
                ],
                "",
            ),
        )
        .await;
        assert_eq!(resp.status, 413, "{path}: {}", resp.text());
    }
    // A bad body is refused before anything opens.
    let mut admin = admin(&rig).await;
    assert!(open_names(&mut admin).await.is_empty());
}

// Bites: a pairing route that asks for a token (a TV has none until it is approved).
#[tokio::test]
async fn the_two_pairing_routes_answer_without_a_token_and_ignore_one_if_it_is_sent() {
    let rig = Rig::new().await;
    let resp = exchange(rig.ws_port, &post(START, None, "{}")).await;
    assert_eq!(resp.status, 200, "{}", resp.text());
    let ask = start(&rig, None).await;
    // A garbage bearer is not a credential here and not an error.
    let body = json!({ "request_id": ask.request_id, "poll_secret": ask.poll_secret }).to_string();
    let resp = exchange(
        rig.ws_port,
        &tv_json_request(POLL, &["Authorization: Bearer not-a-token"], &body),
    )
    .await;
    assert_eq!(resp.status, 200, "{}", resp.text());
    assert_eq!(resp.json(), json!({ "state": "pending" }));
}

// Bites: the code, the poll secret or the token reaching the log, or the daemon logging
// nothing at all about it (the control).
#[tokio::test]
async fn neither_the_code_the_poll_secret_nor_the_token_is_ever_logged() {
    let rig = Rig::new().await;
    let mut admin = admin(&rig).await;
    let ask = start(&rig, Some("Lobby Display")).await;
    poll(&rig, &ask).await;
    assert!(approve(&mut admin, &ask.code).await.ok);
    let resp = poll(&rig, &ask).await;
    let token = resp.json()["token"].as_str().unwrap().to_string();
    // A refused attempt and a revoked one: the error paths log too.
    let wrong = format!(
        "{:06}",
        (ask.code.parse::<u32>().unwrap() + 500_000) % 1_000_000
    );
    let denied_ask = start(&rig, None).await;
    approve(&mut admin, &wrong).await;
    deny(&mut admin, &denied_ask.code).await;
    assert_eq!(unpair(rig.ws_port, &token).await.status, 200);
    assert_eq!(unpair(rig.ws_port, &token).await.status, 401);

    let logs = captured_logs();
    assert!(
        logs.contains("Apple TV") || logs.contains("AppleTv"),
        "control: the daemon logged the pairing, and this test can read its log"
    );
    assert!(!logs.contains(&token), "the TV token is in the log");
    assert!(
        !logs.contains(&token_hash(&token)),
        "the token's hash is in the log"
    );
    assert!(
        !logs.contains(&ask.poll_secret),
        "the poll secret is in the log"
    );
    assert!(
        !contains_digit_run(&logs, &ask.code),
        "the pairing code is in the log"
    );
    assert!(
        !contains_digit_run(&logs, &wrong),
        "a code the approver typed is in the log"
    );
    for raw in &admin.raw {
        assert!(
            !raw.contains(&token),
            "the token reached the approver: {raw}"
        );
        assert!(!raw.contains(&ask.poll_secret), "{raw}");
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// the CLI, against a real daemon
// ═════════════════════════════════════════════════════════════════════════════

// Bites: `device list --pending` printing a code, or not printing the TV's name and time left.
#[tokio::test]
async fn device_list_pending_shows_the_tv_and_the_time_left_but_never_its_code() {
    let rig = Rig::new().await;
    let ask = start(&rig, Some("Lobby Display")).await;
    let client = DaemonClient::connect(&rig.socket_path).await.unwrap();
    let mut out = Vec::new();
    let code = device_cli::list_pending(&client, &mut out).await.unwrap();
    let text = String::from_utf8(out).unwrap();
    assert_eq!(code, device_cli::EXIT_OK);
    assert!(text.contains("Lobby Display"), "{text}");
    assert!(text.contains("min"), "{text}");
    assert!(!contains_digit_run(&text, &ask.code), "{text}");

    // Nothing open.
    let rig = Rig::new().await;
    let client = DaemonClient::connect(&rig.socket_path).await.unwrap();
    let mut out = Vec::new();
    assert_eq!(
        device_cli::list_pending(&client, &mut out).await.unwrap(),
        0
    );
    assert!(String::from_utf8(out)
        .unwrap()
        .contains("No Apple TV is asking to pair"));
}

// Bites: `device approve` approving without asking, asking and then ignoring a "no", or
// not naming the TV and this Mac's key in the question.
#[tokio::test]
async fn device_approve_asks_first_with_the_name_and_the_server_key_and_a_no_approves_nothing() {
    let rig = Rig::new().await;
    let ask = start(&rig, Some("Lobby Display")).await;
    let client = DaemonClient::connect(&rig.socket_path).await.unwrap();

    let fingerprint = "AB12 CD34 EF56 7890";
    let mut out = Vec::new();
    let code = device_cli::approve(
        &client,
        &ask.code,
        false,
        Some(fingerprint),
        || "n\n".to_string(),
        &mut out,
    )
    .await
    .unwrap();
    let text = String::from_utf8(out).unwrap();
    assert_ne!(code, device_cli::EXIT_OK, "{text}");
    assert!(
        text.starts_with(&device_cli::tv_approve_prompt(
            &["Lobby Display".to_string()],
            Some(fingerprint)
        )),
        "{text}"
    );
    assert!(no_tv_in_the_registry(&rig), "a no approved it");
    assert_eq!(poll_state(&rig, &ask).await, "pending");

    // A yes approves it.
    let mut out = Vec::new();
    let code = device_cli::approve(
        &client,
        &ask.code,
        false,
        Some(fingerprint),
        || "y\n".to_string(),
        &mut out,
    )
    .await
    .unwrap();
    assert_eq!(
        code,
        device_cli::EXIT_OK,
        "{}",
        String::from_utf8_lossy(&out)
    );
    assert!(String::from_utf8(out).unwrap().contains("Lobby Display"));
    assert_eq!(poll_state(&rig, &ask).await, "approved");
    assert_eq!(tvs(&rig).len(), 1);
}

// Bites: `--yes` still asking (a script would hang), or approving the wrong request.
#[tokio::test]
async fn device_approve_yes_does_not_ask_and_a_wrong_code_fails_with_a_message() {
    let rig = Rig::new().await;
    let ask = start(&rig, Some("Lobby Display")).await;
    let client = DaemonClient::connect(&rig.socket_path).await.unwrap();

    let mut out = Vec::new();
    let code = device_cli::approve(
        &client,
        &some_other_code(&[&ask.code]),
        true,
        None,
        || panic!("--yes must not ask"),
        &mut out,
    )
    .await
    .unwrap();
    assert_ne!(code, device_cli::EXIT_OK);
    assert!(!out.is_empty(), "a failure says why");
    assert!(no_tv_in_the_registry(&rig));

    let mut out = Vec::new();
    let code = device_cli::approve(&client, &ask.code, true, None, || panic!("no"), &mut out)
        .await
        .unwrap();
    assert_eq!(
        code,
        device_cli::EXIT_OK,
        "{}",
        String::from_utf8_lossy(&out)
    );
    assert_eq!(tvs(&rig).len(), 1);
}

// Bites: `device deny` not reaching the daemon's deny verb.
#[tokio::test]
async fn device_deny_denies_the_request_and_the_tv_hears_denied() {
    let rig = Rig::new().await;
    let ask = start(&rig, Some("Lobby Display")).await;
    let client = DaemonClient::connect(&rig.socket_path).await.unwrap();
    let mut out = Vec::new();
    let code = device_cli::deny(&client, &ask.code, &mut out)
        .await
        .unwrap();
    assert_eq!(
        code,
        device_cli::EXIT_OK,
        "{}",
        String::from_utf8_lossy(&out)
    );
    assert!(String::from_utf8(out).unwrap().contains("Lobby Display"));
    assert_eq!(poll_state(&rig, &ask).await, "denied");
    assert!(no_tv_in_the_registry(&rig));
}

// Bites: a satellite's daemon relaying the TV verbs up (or answering `devices_unavailable`)
// instead of telling the operator where TVs are approved.
#[tokio::test]
async fn a_daemon_that_is_not_a_primary_answers_every_tv_verb_tv_on_the_primary() {
    use nostromo::ipc::decisions::DecisionRegistry;
    use nostromo::ipc::peer_verify::testing::FakePeerVerifier;
    use nostromo::ipc::server::Server;
    use nostromo::ipc::SessionManager;
    use std::sync::{Arc, Mutex};

    install_log_capture();
    let tmp = tempfile::tempdir().unwrap();
    let socket = tmp.path().join("sat.sock");
    let session_mgr = Arc::new(Mutex::new(SessionManager::with_store_path(
        tmp.path().join("session-ids.json"),
    )));
    let decisions = Arc::new(Mutex::new(DecisionRegistry::new()));
    let _server = Server::bind(
        &socket,
        Arc::clone(&session_mgr),
        tmp.path().join("perri-state"),
        decisions,
        Arc::new(FakePeerVerifier::always_app()),
        false,
        nostromo::terminal::TerminalManager::in_memory(),
    )
    .expect("bind a daemon with no registry");

    let mut conn = Rig::unix_at(&socket, vec![]).await;
    for (i, msg) in [
        ClientMsg::DeviceTvRequests {
            request_id: "q1".into(),
        },
        ClientMsg::DeviceTvApprove {
            request_id: "q2".into(),
            code: "123456".into(),
        },
        ClientMsg::DeviceTvDeny {
            request_id: "q3".into(),
            code: "123456".into(),
        },
    ]
    .into_iter()
    .enumerate()
    {
        let rid = format!("q{}", i + 1);
        conn.send(&msg).await;
        let reply = conn
            .next_matching("the refusal", |m| {
                matches!(m, ServerMsg::DeviceAdminError { request_id, .. } if *request_id == rid)
            })
            .await;
        match reply {
            ServerMsg::DeviceAdminError { reason, .. } => assert_eq!(reason, "tv_on_primary"),
            _ => unreachable!(),
        }
    }
    // The CLI turns it into the one line an operator needs.
    let client = DaemonClient::connect(&socket).await.unwrap();
    let mut out = Vec::new();
    let err = device_cli::approve(&client, "123456", true, None, String::new, &mut out)
        .await
        .expect_err("a satellite does not approve TVs");
    assert!(
        format!("{err:#}").contains(device_cli::APPROVE_ON_PRIMARY_LINE),
        "{err:#}"
    );
    assert_eq!(
        device_cli::admin_error_text("tv_on_primary"),
        device_cli::APPROVE_ON_PRIMARY_LINE
    );
    assert_eq!(
        device_cli::APPROVE_ON_PRIMARY_LINE,
        "Approve Apple TVs on the primary."
    );
}

// ═════════════════════════════════════════════════════════════════════════════
// TP1 review follow-ups: `--yes` shows the key, a token nobody holds is revoked,
// a record that cannot be saved is its own refusal
// ═════════════════════════════════════════════════════════════════════════════

const WALL: &str = "/v1/tv/wall";

/// The registry's record of `device_id`.
fn record_of(rig: &Rig, device_id: &str) -> DeviceSummary {
    rig.registry
        .summaries(|_| false)
        .0
        .into_iter()
        .find(|d| d.id == device_id)
        .unwrap_or_else(|| panic!("no record of {device_id}"))
}

/// Put something where the registry's file goes, so the next save fails whoever runs
/// the tests (a read-only directory would not stop root). `heal` puts the disk right.
fn break_the_disk(rig: &Rig) {
    let _ = std::fs::remove_file(&rig.registry_path);
    std::fs::create_dir(&rig.registry_path).expect("a directory where the registry file goes");
}

fn heal_the_disk(rig: &Rig) {
    std::fs::remove_dir(&rig.registry_path).expect("remove the directory in the registry's place");
}

// ── `device approve --yes` ────────────────────────────────────────────────────

// Bites: `--yes` approving silently (an operator who scripts it never sees which key the
// Apple TV's screen must show, the only defence against a machine in the middle).
#[tokio::test]
async fn device_approve_yes_says_which_server_key_the_tvs_screen_must_show_before_it_approves() {
    let rig = Rig::new().await;
    let ask = start(&rig, Some("Lobby Display")).await;
    let client = DaemonClient::connect(&rig.socket_path).await.unwrap();

    let fingerprint = "AB12 CD34 EF56 7890";
    let mut out = Vec::new();
    let code = device_cli::approve(
        &client,
        &ask.code,
        true,
        Some(fingerprint),
        || panic!("--yes must not ask"),
        &mut out,
    )
    .await
    .unwrap();
    let text = String::from_utf8(out).unwrap();
    assert_eq!(code, device_cli::EXIT_OK, "{text}");
    assert!(text.contains(fingerprint), "{text}");
    assert!(
        text.contains("Approving without asking"),
        "it says it did not ask: {text}"
    );
    assert!(
        text.contains(&format!("Server key {fingerprint}")),
        "the key is named as what the TV's screen must show: {text}"
    );
    // The statement comes before the result, not after it.
    let said = text.find("Approving without asking").unwrap();
    let paired = text.find("Paired Apple TV").expect("the result is printed");
    assert!(said < paired, "{text}");
    assert_eq!(tvs(&rig).len(), 1);
}

// Bites: `--yes` hiding that this Mac has no TLS key to compare (the operator would think
// the check passed), or printing an empty key.
#[tokio::test]
async fn device_approve_yes_says_so_when_this_mac_has_no_server_key_to_show() {
    let rig = Rig::new().await;
    let ask = start(&rig, Some("Lobby Display")).await;
    let client = DaemonClient::connect(&rig.socket_path).await.unwrap();

    let mut out = Vec::new();
    let code = device_cli::approve(&client, &ask.code, true, None, || panic!("no"), &mut out)
        .await
        .unwrap();
    let text = String::from_utf8(out).unwrap();
    assert_eq!(code, device_cli::EXIT_OK, "{text}");
    assert!(text.contains("Approving without asking"), "{text}");
    assert!(text.contains("not available"), "{text}");
    assert!(!text.contains("Server key \n"), "no empty key: {text}");
    assert_eq!(tvs(&rig).len(), 1);
}

// Bites: the key line being printed for a `--yes` that then fails to approve anything
// differently from the success path, or `--yes` printing it only on success.
#[tokio::test]
async fn device_approve_yes_with_a_wrong_code_still_said_it_would_not_ask_and_approves_nothing() {
    let rig = Rig::new().await;
    let ask = start(&rig, Some("Lobby Display")).await;
    let client = DaemonClient::connect(&rig.socket_path).await.unwrap();

    let mut out = Vec::new();
    let code = device_cli::approve(
        &client,
        &some_other_code(&[&ask.code]),
        true,
        Some("AB12 CD34"),
        || panic!("--yes must not ask"),
        &mut out,
    )
    .await
    .unwrap();
    let text = String::from_utf8(out).unwrap();
    assert_ne!(code, device_cli::EXIT_OK, "{text}");
    assert!(text.contains("Server key AB12 CD34"), "{text}");
    assert!(no_tv_in_the_registry(&rig));
}

// Bites: the question being reworded, or the "without asking" line leaking into the
// ordinary prompt path (the operator would be told twice, or told it was not asked).
#[tokio::test]
async fn without_yes_the_question_is_the_only_thing_said_before_the_answer() {
    let rig = Rig::new().await;
    let ask = start(&rig, Some("Lobby Display")).await;
    let client = DaemonClient::connect(&rig.socket_path).await.unwrap();

    let mut out = Vec::new();
    device_cli::approve(
        &client,
        &ask.code,
        false,
        Some("AB12 CD34"),
        || "n\n".to_string(),
        &mut out,
    )
    .await
    .unwrap();
    let text = String::from_utf8(out).unwrap();
    let prompt = device_cli::tv_approve_prompt(&["Lobby Display".to_string()], Some("AB12 CD34"));
    assert_eq!(text, format!("{prompt}Not approved.\n"));
    assert!(!text.contains("without asking"), "{text}");
}

// ── an approval nobody collected ──────────────────────────────────────────────

// Bites: an approved request that expires uncollected leaving its record active (a device
// with a token nobody holds, listed as a paired Apple TV for ever), or revoking it as the
// device itself, or attributing the revoke to the operator, who did not do it (it is the
// system's).
#[tokio::test]
async fn an_approval_the_tv_never_collects_is_revoked_by_the_system_when_the_request_expires() {
    let rig = Rig::with_ttl(Duration::from_millis(1_200)).await;
    let mut admin = admin(&rig).await;
    let ask = start(&rig, Some("Living Room")).await;
    let decision = approve(&mut admin, &ask.code).await;
    assert!(decision.ok, "{decision:?}");
    let device_id = decision.device_id.expect("the device it made");
    // Control: right after the approval the record is active; nothing revokes early.
    assert!(record_of(&rig, &device_id).revoked_at.is_none());

    // The TV never polls. The request runs out on its own.
    Rig::wait_until("the uncollected approval's record to be revoked", || {
        record_of(&rig, &device_id).revoked_at.is_some()
    })
    .await;
    let record = record_of(&rig, &device_id);
    assert_eq!(record.revoked_by, Some(RevokedBy::System));

    // The approver's device list is told (the Mac app drops the row), and `device list`
    // shows it as revoked, not active.
    admin
        .next_matching("the device list with the TV revoked", |m| {
            matches!(m, ServerMsg::Devices { devices, .. }
                if devices.iter().any(|d| d.id == device_id && d.revoked_at.is_some()))
        })
        .await;
    let (devices, _) = admin.device_list().await;
    let listed = devices.iter().find(|d| d.id == device_id).expect("listed");
    assert!(listed.revoked_at.is_some(), "{listed:?}");

    // A TV that turns up late is told expired and is given nothing.
    let late = poll(&rig, &ask).await;
    assert_eq!(late.status, 410, "{}", late.text());
    assert_eq!(late.error(), "expired");
}

// Bites: the sweep revoking an approval whose TV did collect its token, or one whose
// request is merely still open, or a neighbour; a paired TV must outlive its request's time.
#[tokio::test]
async fn a_collected_approval_stays_active_past_the_requests_lifetime_and_its_token_keeps_working()
{
    let rig = Rig::with_ttl(Duration::from_millis(1_200)).await;
    let mut admin = admin(&rig).await;
    // One TV that collects, one whose approval nobody collects: only the second goes.
    let collected = pair_tv(&rig, &mut admin, Some("Living Room")).await;
    let ask = start(&rig, Some("Den")).await;
    let decision = approve(&mut admin, &ask.code).await;
    let uncollected = decision.device_id.expect("the device it made");

    Rig::wait_until("the uncollected approval to be revoked", || {
        record_of(&rig, &uncollected).revoked_at.is_some()
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;

    let kept = record_of(&rig, &collected.device_id);
    assert!(kept.revoked_at.is_none(), "{kept:?}");
    assert_eq!(kept.revoked_by, None);
    let resp = exchange(rig.ws_port, &post(WALL, Some(&collected.token), "{}")).await;
    assert_eq!(resp.status, 200, "{}", resp.text());
}

// Bites: a request that expires pending or denied revoking something (there is no record
// to revoke; a stray revoke would hit whichever device the table last named).
#[tokio::test]
async fn a_request_that_expires_without_an_approval_revokes_nobody() {
    let rig = Rig::with_ttl(Duration::from_millis(1_000)).await;
    let mut admin = admin(&rig).await;
    let paired = pair_tv(&rig, &mut admin, Some("Living Room")).await;
    let _pending = start(&rig, Some("Den")).await;
    let denied = start(&rig, Some("Kitchen")).await;
    assert!(deny(&mut admin, &denied.code).await.ok);

    tokio::time::sleep(Duration::from_millis(1_500)).await;
    admin.sync().await;

    let (devices, _) = rig.registry.summaries(|_| false);
    assert_eq!(
        devices.iter().filter(|d| d.revoked_at.is_some()).count(),
        0,
        "{devices:?}"
    );
    assert!(record_of(&rig, &paired.device_id).revoked_at.is_none());
}

// Bites: an approved poll answer that could not be written leaving the record active (the
// token existed only in that answer, so a TV that never received it is paired to nobody).
// A reset the moment the request is sent, so the answer's write finds a dead socket.
#[tokio::test]
async fn an_approval_whose_answer_could_not_be_written_to_the_tv_is_revoked() {
    use tokio::io::AsyncWriteExt;
    let rig = Rig::new().await;
    let mut admin = admin(&rig).await;
    let other = pair_tv(&rig, &mut admin, Some("Den")).await;
    let ask = start(&rig, Some("Living Room")).await;
    let decision = approve(&mut admin, &ask.code).await;
    assert!(decision.ok, "{decision:?}");
    let device_id = decision.device_id.expect("the device it made");
    assert!(record_of(&rig, &device_id).revoked_at.is_none());

    // The TV asks and is gone before the daemon can answer: it sends the poll and closes
    // with a reset, never reading.
    let body = json!({ "request_id": ask.request_id, "poll_secret": ask.poll_secret });
    let mut stream = TcpStream::connect(("127.0.0.1", rig.ws_port))
        .await
        .unwrap();
    stream
        .write_all(&post(POLL, None, &body.to_string()))
        .await
        .unwrap();
    #[allow(deprecated)]
    stream.set_linger(Some(Duration::ZERO)).unwrap();
    drop(stream);

    Rig::wait_until("the record the lost answer carried to be revoked", || {
        record_of(&rig, &device_id).revoked_at.is_some()
    })
    .await;
    assert_eq!(
        record_of(&rig, &device_id).revoked_by,
        Some(RevokedBy::System)
    );
    // The request was closed by that poll: the TV cannot collect it again.
    let again = poll(&rig, &ask).await;
    assert_ne!(again.json()["state"], "approved", "{}", again.text());
    // A TV paired the ordinary way is untouched.
    assert!(record_of(&rig, &other.device_id).revoked_at.is_none());
}

// ── a record that cannot be saved ─────────────────────────────────────────────

// Bites: a failed save reported as `not_found`/`wrong_code`/`expired` (or as success), a
// request closed by the failed attempt, or a retry after the disk is right not pairing.
#[tokio::test]
async fn an_approval_that_cannot_save_the_record_says_save_failed_leaves_the_request_open_and_a_retry_pairs(
) {
    let rig = Rig::new().await;
    let mut admin = admin(&rig).await;
    let ask = start(&rig, Some("Living Room")).await;

    break_the_disk(&rig);
    let failed = approve(&mut admin, &ask.code).await;
    assert!(!failed.ok, "{failed:?}");
    assert_eq!(failed.error.as_deref(), Some("save_failed"), "{failed:?}");
    assert_eq!(failed.device_id, None);
    assert_eq!(failed.name, None);

    // The TV is still waiting and the approver still sees it.
    assert_eq!(poll_state(&rig, &ask).await, "pending");
    assert_eq!(open_names(&mut admin).await, ["Living Room"]);

    // The disk comes right; the same code, the same request, now pairs.
    heal_the_disk(&rig);
    let decision = approve(&mut admin, &ask.code).await;
    assert!(decision.ok, "{decision:?}");
    let resp = poll(&rig, &ask).await;
    assert_eq!(resp.status, 200, "{}", resp.text());
    assert_eq!(resp.json()["state"], "approved");
    let token = resp.json()["token"].as_str().unwrap().to_string();
    let wall = exchange(rig.ws_port, &post(WALL, Some(&token), "{}")).await;
    assert_eq!(wall.status, 200, "{}", wall.text());
}

// Bites: a refused save leaving an Apple TV in the device list that "was not approved"
// (an active record whose token nobody holds that the next successful save would persist),
// or a retry then being given a numbered name for it.
#[tokio::test]
async fn an_approval_that_could_not_be_saved_leaves_no_apple_tv_behind_and_the_retry_keeps_the_name(
) {
    let rig = Rig::new().await;
    let mut admin = admin(&rig).await;
    let ask = start(&rig, Some("Living Room")).await;

    break_the_disk(&rig);
    let failed = approve(&mut admin, &ask.code).await;
    assert_eq!(failed.error.as_deref(), Some("save_failed"), "{failed:?}");
    assert!(
        no_tv_in_the_registry(&rig),
        "nothing was approved, so no TV is listed: {:?}",
        tvs(&rig)
    );
    let (devices, _) = admin.device_list().await;
    assert!(
        devices.iter().all(|d| d.kind != DeviceKind::AppleTv),
        "{devices:?}"
    );

    heal_the_disk(&rig);
    let decision = approve(&mut admin, &ask.code).await;
    assert!(decision.ok, "{decision:?}");
    assert_eq!(
        decision.name.as_deref(),
        Some("Living Room"),
        "{decision:?}"
    );
    assert_eq!(tvs(&rig).len(), 1);
}

// Bites: the CLI answering a failed save with "No Apple TV is asking to pair." (the
// operator would go looking for a request that is open) or an unexplained "refused".
#[tokio::test]
async fn device_approve_tells_the_operator_the_disk_is_the_trouble_when_the_record_cannot_be_saved()
{
    let rig = Rig::new().await;
    let ask = start(&rig, Some("Lobby Display")).await;
    let client = DaemonClient::connect(&rig.socket_path).await.unwrap();

    break_the_disk(&rig);
    for yes in [true, false] {
        let mut out = Vec::new();
        let code = device_cli::approve(
            &client,
            &ask.code,
            yes,
            Some("AB12 CD34"),
            || "y\n".to_string(),
            &mut out,
        )
        .await
        .unwrap();
        let text = String::from_utf8(out).unwrap();
        assert_eq!(code, device_cli::EXIT_FAILED, "yes={yes}: {text}");
        assert!(
            text.contains(
                "Could not save the new device, so nothing was approved. Check the disk and try again."
            ),
            "yes={yes}: {text}"
        );
        assert!(
            !text.contains("No Apple TV is asking to pair"),
            "yes={yes}: {text}"
        );
        assert!(!text.contains("save_failed"), "no wire name: {text}");
    }

    // The request is still open for the retry, and `device list --pending` says so.
    let mut out = Vec::new();
    device_cli::list_pending(&client, &mut out).await.unwrap();
    assert!(String::from_utf8(out).unwrap().contains("Lobby Display"));
    heal_the_disk(&rig);
    let mut out = Vec::new();
    let code = device_cli::approve(&client, &ask.code, true, None, || panic!("no"), &mut out)
        .await
        .unwrap();
    assert_eq!(
        code,
        device_cli::EXIT_OK,
        "{}",
        String::from_utf8_lossy(&out)
    );
}
