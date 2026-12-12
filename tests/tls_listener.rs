//! TLS on the device listener's own port, from outside: real rustls handshakes
//! in-process against the real listener (`tests/support/ws_rig.rs`), with a
//! client that pins the daemon's key the way THE WIRE says a device must
//! (`tests/support/tls_rig.rs`, written from the formula, not from the
//! daemon's code).
//!
//! What these pin (the numbers are the plan's cases):
//! 1. one port serves both: a first byte `0x16` is TLS, anything else is
//!    plaintext exactly as before, and one device may use both at once; TLS is
//!    1.3 only;
//! 2. pairing over TLS, and the pairing link carries `fp=` and the fingerprint;
//! 3. the watch's HTTP path over TLS, with `Origin` still refused;
//! 4. a satellite's uplink over TLS;
//! 5. a wrong pin never gets a request through;
//! 6. a stalled or garbled handshake is cut at the handshake deadline and holds
//!    its unauthenticated slot meanwhile; a handshake that leads to no request
//!    is charged to the address like an unauthenticated upgrade;
//! 7. `require_tls`: exactly the 426 bytes for network plaintext, loopback
//!    exempt, fail closed with no identity; how loopback is decided;
//! 8. token rotation is a re-authentication: a fresh code from a secure issuer
//!    (and a signature from the Act key on a device that holds Act), over TLS
//!    only, for the device itself, at most five an hour; a thief holding the old
//!    token can neither rotate it nor use it once the real device has secured
//!    itself; the replaced token is refused as unknown and flagged, never
//!    revoked; `token_secured` says what "Secure" means;
//! 9. `last_transport` per device, listed and persisted;
//! 11. with no identity nothing claims TLS;
//! 12. no key, token, code, proof or frame text in any log line, with the `log`
//!     crate bridged and TRACE on.
//!
//! The identity itself (files, modes, reissue, rotate, the CLI) is
//! `tests/tls_identity.rs`; the wire shapes are `tests/tls_wire_golden.rs`; the
//! registry's side of rotation (promotion, the clock, `devices.json`) is
//! `tests/device_token_rotation.rs`.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::Utc;
use nostromo::device_cli::{format_device_list, outcome_report, pairing_key_lines};
use nostromo::ipc::device_hub::{AdmissionGate, RotateRequest, ROTATE_LIMIT, ROTATE_WINDOW};
use nostromo::ipc::devices::{
    DeviceKind, DeviceStanding, DeviceSummary, Egress, LastTransport, PairOutcomeKind,
    PairRefusedReason, SatelliteAdmin,
};
use nostromo::ipc::protocol::{ClientMsg, ServerMsg, Topic, FEATURE_TLS};
use nostromo::ipc::tls::{self, Identity};
use nostromo::ipc::ws::WsLimits;
use rustls::pki_types::ServerName;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::Notify;
use tokio_tungstenite::tungstenite::Error as WsError;

#[path = "support/ws_rig.rs"]
mod rig;
use rig::*;
#[path = "support/watch_rig.rs"]
mod watch;
use watch::*;
#[path = "support/tls_rig.rs"]
mod tls_rig;
use tls_rig::*;

const SNAPSHOT: &str = "/v1/watch/snapshot";
const PAIR: &str = "/v1/watch/pair";
const ATTACH: &str = "/v1/watch/attach";
const ACT: &str = "/v1/watch/act";

/// A real P-256 point that is not any daemon's key (`tests/fixtures/tls/pin-vector.json`).
const OTHER_POINT_HEX: &str = "04b20cab7dc8e830b5d4238d50b798bcfe4264e62a62053921f28acf2c73d4f22ddfac693276c6d24478d4e7e98787bcec5a93e442d1ed4b3ac7395f64e32abade";

fn has_tls_feature(features: &[String]) -> bool {
    features.iter().any(|f| f == FEATURE_TLS)
}

/// The pin's base64url part (what `fp=` carries).
fn fp_of(id: &Identity) -> String {
    id.pin()
        .strip_prefix("sha256/")
        .expect("a pin starts sha256/")
        .to_string()
}

/// `id`'s record in `devices.json`, as JSON.
fn record(rig: &Rig, id: &str) -> Value {
    let file: Value =
        serde_json::from_str(&std::fs::read_to_string(&rig.registry_path).unwrap()).unwrap();
    file["devices"]
        .as_array()
        .expect("devices")
        .iter()
        .find(|d| d["id"] == id)
        .cloned()
        .unwrap_or_else(|| panic!("no record {id} in devices.json"))
}

/// Redeem `code` on a fresh TLS pairing socket: the one reply.
async fn tls_redeem(rig: &Rig, pin: &str, code: &str, name: &str) -> ServerMsg {
    let mut sock = tls_ws(rig.ws_port, pin, None).await;
    sock.send(&ClientMsg::Pair {
        code: code.to_string(),
        name: name.to_string(),
        kind: DeviceKind::Iphone,
        replace: false,
    })
    .await;
    sock.next_matching("the reply to Pair", |m| {
        matches!(m, ServerMsg::Paired { .. } | ServerMsg::PairRefused { .. })
    })
    .await
}

fn paired_token(reply: ServerMsg) -> String {
    match reply {
        ServerMsg::Paired { token, .. } => token.0,
        other => panic!("expected Paired, got {other:?}"),
    }
}

fn watch_pair_body(code: &str) -> String {
    json!({"code": code, "name": "Watch"}).to_string()
}

/// `(device_id, token)` of a `Paired` reply.
fn paired_ids(reply: ServerMsg) -> (String, String) {
    match reply {
        ServerMsg::Paired {
            device_id, token, ..
        } => (device_id, token.0),
        other => panic!("expected Paired, got {other:?}"),
    }
}

/// An open pairing as the rig's admin helpers know it.
fn rig_pairing(p: &KeyedPairing) -> Pairing {
    Pairing {
        pairing_id: p.pairing_id.clone(),
        code: p.code.clone(),
        server_url: p.server_url.clone(),
        request_id: String::new(),
    }
}

/// `conn`'s device, secured with a fresh code from `admin` (the primary's own
/// socket: a secure issuer): the new, pending token.
async fn secure_with_a_local_code(admin: &mut Conn, conn: &mut Conn) -> String {
    let code = pair_start_keyed(admin, None).await.code;
    new_token(rotate_on(conn, &code, None).await)
}

/// What a connection that presents `token` is told, and how it is closed:
/// every frame the daemon sent (as text) and the close code. `pin` `None` is
/// plaintext.
async fn denial(port: u16, pin: Option<&str>, token: &str) -> (Vec<String>, Option<u16>) {
    let mut conn = match pin {
        Some(pin) => tls_ws(port, pin, Some(token)).await,
        None => Conn::ws(port, Some(token)).await,
    };
    let _ = conn
        .try_send_text(serde_json::to_string(&Conn::hello(&[], false)).unwrap())
        .await;
    let code = conn.expect_close().await;
    (conn.raw.clone(), code)
}

/// A `WARN` line naming `device_id` is in the log.
fn warned_about(device_id: &str) -> bool {
    captured_logs()
        .lines()
        .any(|l| l.contains("WARN") && l.contains(device_id))
}

// ── 1. one port, chosen by the first byte ─────────────────────────────────────

#[tokio::test]
async fn a_paired_phone_connects_over_tls_and_its_welcome_lists_tls_v1() {
    let rig = Rig::new().await;
    let id = secure(&rig);
    let phone = rig.mint_device("iPhone");
    let mut conn = tls_device(&rig, id.pin(), &phone.token, vec![]).await;
    assert!(has_tls_feature(&conn.features()), "{:?}", conn.features());
    conn.sync().await;
    assert_eq!(conn.closed, None);
    assert!(rig.hub.is_connected(&phone.device_id));
}

#[tokio::test]
async fn the_same_token_still_works_over_plaintext_and_one_device_may_use_both_at_once() {
    let rig = Rig::new().await;
    let id = secure(&rig);
    let phone = rig.mint_device("iPhone");
    let mut secure_conn = tls_device(&rig, id.pin(), &phone.token, vec![]).await;
    // An older phone that knows nothing of TLS, at the same time.
    let mut plain = rig.device(&phone.token, &[], vec![]).await;
    assert!(has_tls_feature(&plain.features()), "{:?}", plain.features());
    secure_conn.sync().await;
    plain.sync().await;
    secure_conn.sync().await;
    assert_eq!(secure_conn.closed, None);
    assert_eq!(plain.closed, None);
    assert!(rig.hub.is_connected(&phone.device_id));
}

#[tokio::test]
async fn the_listener_offers_alpn_http_1_1_and_negotiates_tls_1_3() {
    let rig = Rig::new().await;
    let id = secure(&rig);
    let watch = mint_watch(&rig, "Watch");
    // A client that offers both versions gets 1.3.
    let s = tls_stream(rig.ws_port, id.pin()).await.expect("TLS");
    assert_eq!(s.get_ref().1.alpn_protocol(), Some(&b"http/1.1"[..]));
    assert_eq!(
        s.get_ref().1.protocol_version(),
        Some(rustls::ProtocolVersion::TLSv1_3)
    );
    drop(s);

    let only_13 = client_config_for(id.pin(), &[&rustls::version::TLS13]);
    let mut s13 = tls_stream_with(rig.ws_port, only_13, "127.0.0.1")
        .await
        .expect("TLS 1.3 is served");
    s13.write_all(&post(SNAPSHOT, Some(&watch.token), "{}"))
        .await
        .unwrap();
    let (raw, closed) = read_to_close(&mut s13, READ_TIMEOUT).await;
    assert!(closed);
    assert_eq!(parse_response(raw).status, 200);
}

#[tokio::test]
async fn a_tls_1_2_only_client_fails_the_handshake_and_the_listener_is_unharmed() {
    let rig = Rig::new().await;
    let id = secure(&rig);
    let phone = rig.mint_device("iPhone");
    let only_12 = client_config_for(id.pin(), &[&rustls::version::TLS12]);
    for _ in 0..3 {
        let failed = tls_stream_with(rig.ws_port, only_12.clone(), "127.0.0.1").await;
        assert!(failed.is_err(), "a TLS 1.2 handshake was completed");
    }
    // Nothing reached the daemon's request handling, and 1.3 still works.
    assert!(!rig.hub.is_connected(&phone.device_id));
    tls_token_outcome(rig.ws_port, id.pin(), &phone.token)
        .await
        .expect("a TLS 1.3 client is served after the failures");
}

#[tokio::test]
async fn sni_is_ignored_any_server_name_gets_the_daemons_certificate() {
    let rig = Rig::new().await;
    let id = secure(&rig);
    for name in ["nostromo", "tokyo.example", "127.0.0.1"] {
        let s = tls_stream_with(rig.ws_port, client_config(id.pin()), name)
            .await
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(peer_cert(&s), id.cert_der(), "{name}");
    }
}

// ── 2. pairing over TLS ───────────────────────────────────────────────────────

#[tokio::test]
async fn a_phone_pairs_over_tls_and_the_link_carries_the_pin_and_the_fingerprint() {
    let rig = Rig::new().await;
    let id = secure(&rig);
    // The identity's pin and fingerprint are the formula over the key the
    // listener presents (computed here independently of the daemon).
    let spki = spki_in_cert(id.cert_der()).expect("a P-256 key in the certificate");
    assert_eq!(id.pin(), pin_of(&spki));
    assert_eq!(id.fingerprint(), fingerprint_of(&spki));

    let mut admin = rig.unix(vec![], false).await;
    let pairing = pair_start_keyed(&mut admin, None).await;
    let keys: Vec<String> = link_query(&pairing.server_url)
        .into_iter()
        .map(|(k, _)| k)
        .collect();
    assert_eq!(
        keys,
        ["v", "host", "port", "code", "fp"],
        "{}",
        pairing.server_url
    );
    assert_eq!(link_param(&pairing.server_url, "v").as_deref(), Some("1"));
    assert_eq!(link_param(&pairing.server_url, "fp"), Some(fp_of(&id)));
    assert_eq!(
        pairing.server_fingerprint.as_deref(),
        Some(id.fingerprint())
    );
    assert_eq!(pairing.raw["server_fingerprint"], json!(id.fingerprint()));

    let mut sock = tls_ws(rig.ws_port, id.pin(), None).await;
    assert!(has_tls_feature(&pairing_hello(&mut sock).await));
    assert!(
        matches!(
            sock.pair_check(&pairing.code, None).await,
            ServerMsg::PairOffer { .. }
        ),
        "PairCheck over TLS is answered with an offer"
    );
    sock.send(&ClientMsg::Pair {
        code: pairing.code.clone(),
        name: "Ada's iPhone".into(),
        kind: DeviceKind::Iphone,
        replace: false,
    })
    .await;
    let token = paired_token(
        sock.next_matching("Paired", |m| {
            matches!(m, ServerMsg::Paired { .. } | ServerMsg::PairRefused { .. })
        })
        .await,
    );
    let as_rig = Pairing {
        pairing_id: pairing.pairing_id.clone(),
        code: pairing.code.clone(),
        server_url: pairing.server_url.clone(),
        request_id: String::new(),
    };
    assert!(matches!(
        admin.outcome_of(&as_rig, Duration::from_secs(2)).await,
        ServerMsg::DevicePairOutcome { .. }
    ));
    tls_token_outcome(rig.ws_port, id.pin(), &token)
        .await
        .expect("the token minted over TLS works over TLS");
}

#[test]
fn device_pair_prints_the_server_key_and_for_a_satellite_both_commands_to_run_there() {
    let fp = "rhiRHf52-8ly7bTSm8h2Ybx-R5K3wjN8fy8IVWSSWAM";
    let url = format!("nostromo://pair?v=1&host=100.64.0.7&port=47101&code=123456&fp={fp}");
    assert_eq!(
        pairing_key_lines(&url, Some("AE18 911D FE76 FBC9"), None),
        vec!["Server key: AE18 911D FE76 FBC9".to_string()]
    );
    assert_eq!(
        pairing_key_lines(&url, Some("AE18 911D FE76 FBC9"), Some("kobe")),
        vec![
            "Server key: AE18 911D FE76 FBC9".to_string(),
            format!(
                "New satellite: nostromo uplink pair --url wss://100.64.0.7:47101 --pin sha256/{fp} 123456"
            ),
            format!("Already enrolled: nostromo uplink secure --pin sha256/{fp} 123456"),
        ]
    );
    let bare = "nostromo://pair?v=1&host=100.64.0.7&port=47101&code=123456";
    assert!(pairing_key_lines(bare, None, None).is_empty());
    assert!(pairing_key_lines(bare, None, Some("kobe")).is_empty());
}

#[test]
fn device_pair_says_secured_when_a_code_secures_a_device_or_a_satellite() {
    let (line, exit) = outcome_report(PairOutcomeKind::Secured, Some("kobe"));
    assert_eq!(line, "Secured kobe.");
    assert_eq!(exit, nostromo::device_cli::EXIT_OK);
}

// ── 3. the watch's HTTP path over TLS ─────────────────────────────────────────

#[tokio::test]
async fn a_watch_pairs_and_reads_its_snapshot_over_tls_and_the_pair_answer_carries_the_pin() {
    let rig = Rig::new().await;
    let id = secure(&rig);
    let mut admin = rig.unix(vec![], false).await;
    let pairing = admin.pair_start(None).await;

    let resp = tls_exchange(
        rig.ws_port,
        id.pin(),
        &post(PAIR, None, &watch_pair_body(&pairing.code)),
    )
    .await;
    assert_eq!(resp.status, 200, "{}", resp.text());
    let body = resp.json();
    assert_eq!(body["pin"], json!(id.pin()), "{body}");
    let token = body["token"].as_str().expect("a token").to_string();
    let device_id = body["device_id"].as_str().expect("an id").to_string();
    assert_eq!(rig.registry.kind_of(&device_id), Some(DeviceKind::Watch));

    let snap = tls_exchange(rig.ws_port, id.pin(), &post(SNAPSHOT, Some(&token), "{}")).await;
    assert_eq!(snap.status, 200, "{}", snap.text());
    assert!(snap.json()["frames"].is_array(), "{}", snap.text());
    assert_eq!(snap.header("Cache-Control"), Some("no-store"));
    assert_eq!(snap.header("Connection"), Some("close"));
}

#[tokio::test]
async fn a_watchs_attach_and_act_are_answered_over_tls() {
    let rig = Rig::new().await;
    let id = secure(&rig);
    let watch = mint_watch(&rig, "Watch");
    let attach = tls_exchange(
        rig.ws_port,
        id.pin(),
        &post(
            ATTACH,
            Some(&watch.token),
            &json!({"host": "nowhere", "tag": "cody-1"}).to_string(),
        ),
    )
    .await;
    assert_eq!(attach.status, 200, "{}", attach.text());
    assert_eq!(
        types_of(attach.json()["frames"].as_array().expect("frames")),
        ["host_unavailable"]
    );
    let act = tls_exchange(
        rig.ws_port,
        id.pin(),
        &post(
            ACT,
            Some(&watch.token),
            &json!({"type": "ping"}).to_string(),
        ),
    )
    .await;
    assert!(act.status < 500, "{}", act.text());
    assert!(act.json().is_object(), "{}", act.text());
}

#[tokio::test]
async fn a_phone_asking_for_a_watch_code_is_told_the_pin_with_it() {
    let rig = Rig::new().await;
    let id = secure(&rig);
    let phone = act_phone(&rig, "iPhone");
    let mut conn = rig.device(&phone.minted.token, &[], vec![]).await;
    let (msg, action_id) = phone.request();
    conn.send(&msg).await;
    let want = action_id.clone();
    match conn
        .next_matching("the watch code", move |m| {
            matches!(m, ServerMsg::DeviceWatchPairing { request_id, .. } if *request_id == want)
        })
        .await
    {
        ServerMsg::DeviceWatchPairing { pin, .. } => assert_eq!(pin.as_deref(), Some(id.pin())),
        _ => unreachable!(),
    }
}

#[tokio::test]
async fn an_origin_header_is_still_forbidden_over_tls_on_an_upgrade_and_on_a_watch_path() {
    let rig = Rig::new().await;
    let id = secure(&rig);
    let phone = rig.mint_device("iPhone");
    let watch = mint_watch(&rig, "Watch");

    let refused = try_tls_ws(
        rig.ws_port,
        id.pin(),
        Some(&phone.token),
        "/",
        &[("Origin", "http://evil.example")],
    )
    .await
    .err()
    .expect("an upgrade with an Origin is refused");
    assert_eq!(refused.status(), Some(403), "{refused:?}");
    assert!(!rig.hub.is_connected(&phone.device_id));

    let auth = format!("Authorization: Bearer {}", watch.token);
    let resp = tls_exchange(
        rig.ws_port,
        id.pin(),
        &request_with(
            "POST",
            SNAPSHOT,
            &[
                "Host: 127.0.0.1",
                "Origin: http://evil.example",
                "Content-Type: application/json",
                "Content-Length: 2",
                &auth,
            ],
            "{}",
        ),
    )
    .await;
    assert_eq!(resp.status, 403, "{}", resp.text());
    assert_eq!(resp.error(), "origin");

    // Control: the same, without the Origin, is served.
    tls_token_outcome(rig.ws_port, id.pin(), &phone.token)
        .await
        .expect("served");
}

// ── 4. a satellite's uplink over TLS ──────────────────────────────────────────

fn job(id: &str) -> nostromo::mother::MotherJob {
    serde_json::from_value(json!({
        "id": id, "state": "awaiting", "title": "MARKER-title", "repo": "/code/blog",
        "question": "MARKER-question", "activity": "gate_hold",
    }))
    .unwrap()
}

#[tokio::test]
async fn a_satellite_uplink_over_tls_is_admitted_and_its_publish_reaches_the_primarys_subscribers()
{
    let rig = Rig::new().await;
    let id = secure(&rig);
    let (_, token) = enrol_satellite(&rig, "kobe", Egress::Personal);
    let mut sat = UplinkSat::connect(&rig, Some(id.pin()), "kobe", Egress::Personal, &token).await;
    let welcome = sat
        .seen
        .iter()
        .find(|f| f["msg"]["type"] == "welcome")
        .cloned()
        .expect("the satellite's Welcome");
    assert!(
        welcome["msg"]["features"]
            .as_array()
            .is_some_and(|f| f.iter().any(|x| x == FEATURE_TLS)),
        "{welcome}"
    );

    let mut watcher = rig.unix(vec![Topic::MotherJobs], false).await;
    sat.publish(ServerMsg::MotherJobs {
        jobs: vec![job("0123456789abcdef")],
        host: Some("kobe".into()),
    })
    .await;
    match watcher
        .next_matching("the satellite's jobs", |m| {
            matches!(m, ServerMsg::MotherJobs { .. })
        })
        .await
    {
        ServerMsg::MotherJobs { jobs, host } => {
            assert_eq!(host.as_deref(), Some("kobe"));
            assert_eq!(jobs[0].title, "MARKER-title");
        }
        _ => unreachable!(),
    }
}

// ── 5. a wrong pin ────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_client_with_the_wrong_pin_fails_the_handshake_and_the_daemon_sees_no_request() {
    let rig = Rig::new().await;
    let id = secure(&rig);
    let phone = rig.mint_device("iPhone");
    let mut admin = rig.unix(vec![], false).await;
    let pairing = admin.pair_start(None).await;
    let other_key = pin_of(&unhex(&format!("{SPKI_PREFIX_HEX}{OTHER_POINT_HEX}")));
    assert_ne!(other_key, id.pin());

    for pin in [WRONG_PIN, other_key.as_str()] {
        for token in [Some(phone.token.as_str()), None] {
            let failed = try_tls_ws(rig.ws_port, pin, token, "/", &[])
                .await
                .err()
                .unwrap_or_else(|| panic!("a client pinned to {pin} got through"));
            assert!(matches!(failed, TlsFail::Tls(_)), "{failed:?}");
        }
    }
    // The daemon never saw the token: not connected, never seen.
    assert!(!rig.hub.is_connected(&phone.device_id));
    let (devices, _) = rig.registry.summaries(|_| false);
    assert_eq!(named(&devices, "iPhone").last_seen_at, None);
    // Nor the pairing socket: the code is still good, over the right pin.
    paired_token(tls_redeem(&rig, id.pin(), &pairing.code, "Ada's iPhone").await);
}

// ── 6. a stalled or garbled handshake ─────────────────────────────────────────

/// One unauthenticated connection per address, and a short deadline.
fn tight() -> WsLimits {
    WsLimits {
        handshake_timeout: Duration::from_millis(1000),
        max_unauthenticated_per_ip: 1,
        ..Default::default()
    }
}

/// The first flight of a real TLS handshake (the ClientHello), as bytes.
fn client_hello(pin: &str) -> Vec<u8> {
    let mut c = rustls::ClientConnection::new(
        client_config(pin),
        ServerName::try_from("127.0.0.1".to_string()).unwrap(),
    )
    .unwrap();
    let mut out = Vec::new();
    while c.wants_write() {
        c.write_tls(&mut out).unwrap();
    }
    out
}

#[tokio::test]
async fn a_client_that_starts_tls_and_stalls_holds_its_slot_until_the_deadline_cuts_it() {
    let rig = Rig::with_limits(tight()).await;
    let id = secure(&rig);
    let watch = mint_watch(&rig, "Watch");

    let mut stalled = TcpStream::connect(("127.0.0.1", rig.ws_port))
        .await
        .unwrap();
    stalled.write_all(&client_hello(id.pin())).await.unwrap();
    // The daemon answers the hello: it is in the TLS handshake now.
    let mut first = [0u8; 1];
    let n = tokio::time::timeout(READ_TIMEOUT, stalled.read(&mut first))
        .await
        .expect("the daemon answered the ClientHello")
        .unwrap();
    assert_eq!((n, first[0]), (1, 0x16), "a TLS handshake record");

    // Meanwhile a second connection from the same address finds the one slot
    // taken: it is dropped without a byte of service.
    let mut second = TcpStream::connect(("127.0.0.1", rig.ws_port))
        .await
        .unwrap();
    let _ = second
        .write_all(&post(SNAPSHOT, Some(&watch.token), "{}"))
        .await;
    let (bytes, closed) = read_until_close(&mut second, Duration::from_millis(600)).await;
    assert!(
        closed && bytes.is_empty(),
        "served while a stalled TLS handshake held the only slot: {:?}",
        String::from_utf8_lossy(&bytes)
    );

    // The stalled one is cut by the deadline...
    let (_, cut) = read_to_close(&mut stalled, Duration::from_secs(4)).await;
    assert!(cut, "a stalled TLS handshake was held past the deadline");
    // ...and its slot is free again.
    assert_eq!(http_snapshot(rig.ws_port, &watch.token).await.status, 200);
}

#[tokio::test]
async fn a_lone_handshake_byte_or_garbage_after_it_is_closed_by_the_deadline_and_never_answered_as_http(
) {
    let rig = Rig::with_limits(tight()).await;
    let _id = secure(&rig);
    let watch = mint_watch(&rig, "Watch");
    let garbage: Vec<u8> = [0x16u8]
        .into_iter()
        .chain(
            b"POST /v1/watch/snapshot HTTP/1.1\r\nHost: x\r\nContent-Length: 2\r\n\r\n{}"
                .iter()
                .copied(),
        )
        .collect();
    for (what, bytes) in [
        ("a lone 0x16", vec![0x16u8]),
        (
            "a record header and nothing after it",
            vec![0x16, 0x03, 0x01, 0x02, 0x00],
        ),
        ("an HTTP request after 0x16", garbage),
    ] {
        let started = Instant::now();
        let mut s = TcpStream::connect(("127.0.0.1", rig.ws_port))
            .await
            .unwrap();
        s.write_all(&bytes).await.unwrap();
        let (answer, closed) = read_to_close(&mut s, Duration::from_secs(4)).await;
        assert!(closed, "{what}: left open past the deadline");
        assert!(
            !String::from_utf8_lossy(&answer).contains("HTTP/1.1"),
            "{what}: answered as plaintext HTTP"
        );
        assert!(started.elapsed() < Duration::from_secs(4), "{what}");
    }
    // Every slot was released.
    assert_eq!(http_snapshot(rig.ws_port, &watch.token).await.status, 200);
}

// ── 7. require_tls ────────────────────────────────────────────────────────────

/// The refusal, as THE WIRE writes it.
const REFUSAL: &[u8] = b"HTTP/1.1 426 Upgrade Required\r\nContent-Type: application/json\r\nCache-Control: no-store\r\nConnection: close\r\nX-Nostromo-Refused: tls_required\r\nContent-Length: 24\r\n\r\n{\"error\":\"tls_required\"}";

/// A rig with `require_tls` on whose loopback peers count as the network.
async fn refusing_rig(with_identity: bool) -> (Rig, Option<Identity>) {
    let rig = Rig::new().await;
    let id = with_identity.then(|| secure(&rig));
    rig.hub.set_require_tls(true);
    rig.hub.treat_loopback_as_network();
    (rig, id)
}

/// Every kind of plaintext request the listener serves, labelled.
fn every_plaintext_request(phone_token: &str, watch_token: &str) -> Vec<(&'static str, Vec<u8>)> {
    vec![
        (
            "an upgrade with a token",
            upgrade_request(Some(phone_token)),
        ),
        (
            "an upgrade without a token (pairing)",
            upgrade_request(None),
        ),
        ("a watch snapshot", post(SNAPSHOT, Some(watch_token), "{}")),
        (
            "a watch pairing",
            post(PAIR, None, &watch_pair_body("123456")),
        ),
    ]
}

#[tokio::test]
async fn with_require_tls_network_plaintext_gets_exactly_the_426_and_nothing_else() {
    let (rig, _id) = refusing_rig(true).await;
    let phone = rig.mint_device("iPhone");
    let watch = mint_watch(&rig, "Watch");
    assert_eq!(tls::HTTP_426_TLS_REQUIRED, REFUSAL);
    for (what, req) in every_plaintext_request(&phone.token, &watch.token) {
        let raw = plain_exchange_raw(rig.ws_port, &req).await;
        assert_eq!(raw, REFUSAL, "{what}: {}", String::from_utf8_lossy(&raw));
    }
    // A real WebSocket client is told 426: never an Unauthorized or a 4001,
    // which an older phone would read as "unpaired".
    match Conn::try_ws(rig.ws_port, Some(&phone.token), "/").await {
        Err(WsError::Http(resp)) => assert_eq!(resp.status().as_u16(), 426),
        Err(e) => panic!("refused some other way: {e}"),
        Ok(_) => panic!("a plaintext upgrade from the network was served"),
    }
    assert!(!rig.hub.is_connected(&phone.device_id));
    assert_eq!(
        rig.registry.standing(&phone.device_id),
        Some(DeviceStanding::Active)
    );
}

#[tokio::test]
async fn with_require_tls_tls_is_still_served_to_a_phone_a_pairing_socket_and_a_watch() {
    let (rig, id) = refusing_rig(true).await;
    let id = id.unwrap();
    let phone = rig.mint_device("iPhone");
    let watch = mint_watch(&rig, "Watch");
    tls_token_outcome(rig.ws_port, id.pin(), &phone.token)
        .await
        .expect("a phone over TLS");
    let mut sock = tls_ws(rig.ws_port, id.pin(), None).await;
    assert!(has_tls_feature(&pairing_hello(&mut sock).await));
    let snap = tls_exchange(
        rig.ws_port,
        id.pin(),
        &post(SNAPSHOT, Some(&watch.token), "{}"),
    )
    .await;
    assert_eq!(snap.status, 200, "{}", snap.text());
}

#[tokio::test]
async fn with_require_tls_loopback_plaintext_is_still_served() {
    let rig = Rig::new().await;
    let _id = secure(&rig);
    rig.hub.set_require_tls(true);
    let phone = rig.mint_device("iPhone");
    let watch = mint_watch(&rig, "Watch");
    let mut conn = rig.device(&phone.token, &[], vec![]).await;
    conn.sync().await;
    let mut sock = rig.pairing_socket().await;
    pairing_hello(&mut sock).await;
    assert_eq!(http_snapshot(rig.ws_port, &watch.token).await.status, 200);
}

#[tokio::test]
async fn with_require_tls_and_no_identity_network_plaintext_still_gets_426_never_service() {
    let (rig, id) = refusing_rig(false).await;
    assert!(id.is_none());
    let phone = rig.mint_device("iPhone");
    let watch = mint_watch(&rig, "Watch");
    for (what, req) in every_plaintext_request(&phone.token, &watch.token) {
        let raw = plain_exchange_raw(rig.ws_port, &req).await;
        assert_eq!(raw, REFUSAL, "{what}: {}", String::from_utf8_lossy(&raw));
    }
    assert!(!rig.hub.is_connected(&phone.device_id));
}

#[tokio::test]
async fn a_426_counts_against_the_unauthenticated_upgrade_limit() {
    let (rig, id) = refusing_rig(true).await;
    let id = id.unwrap();
    let phone = rig.mint_device("iPhone");
    for n in 1..=20 {
        let raw = plain_exchange_raw(rig.ws_port, &upgrade_request(None)).await;
        assert_eq!(raw, REFUSAL, "attempt {n}");
    }
    // The 21st unauthenticated attempt from this address in the minute is
    // over the limit, even over TLS...
    // (an address over the limit is closed before its TLS handshake, or
    // answered 429 at the upgrade).
    let over = try_tls_ws(rig.ws_port, id.pin(), None, "/", &[])
        .await
        .err()
        .expect("over the upgrade limit");
    assert!(
        matches!(over, TlsFail::Tls(_)) || over.status() == Some(429),
        "{over:?}"
    );
    // ...and while the address is over the limit even a paired device's TLS
    // handshake is closed unanswered: the handshake is work the server does
    // before it can see any token (S2).
    let paired = try_tls_ws(rig.ws_port, id.pin(), Some(&phone.token), "/", &[])
        .await
        .err()
        .expect("an address over the limit gets no TLS handshake");
    assert!(matches!(paired, TlsFail::Tls(_)), "{paired:?}");
}

#[tokio::test]
async fn a_refused_plaintext_request_never_checks_its_token_so_a_pending_rotation_is_not_used_up() {
    let (rig, id) = refusing_rig(true).await;
    let id = id.unwrap();
    let phone = rig.mint_device("iPhone");
    let pending = rig
        .registry
        .rotate_token_at(&phone.device_id, Utc::now())
        .expect("a rotation");
    let raw = plain_exchange_raw(rig.ws_port, &upgrade_request(Some(&pending))).await;
    assert_eq!(raw, REFUSAL);
    // Had the refusal looked the token up, the new one would now be current
    // and the old one dead.
    tls_token_outcome(rig.ws_port, id.pin(), &phone.token)
        .await
        .expect("the old token still works");
}

// ── 8. token rotation ─────────────────────────────────────────────────────────

/// One rotation request straight at the hub, at the instant `now`, from a
/// connection admitted with `admitted_token`.
fn hub_rotate(
    rig: &Rig,
    device_id: &str,
    admitted_token: &str,
    secure: bool,
    code: &str,
    proof: Option<&str>,
    now: Instant,
) -> ServerMsg {
    let admitted = token_hash(admitted_token);
    rig.hub.rotate_token_at(
        &RotateRequest {
            request_id: "rq-1",
            device_id,
            admitted_token_hash: &admitted,
            secure,
            code,
            proof,
        },
        now,
        Utc::now(),
    )
}

#[tokio::test]
async fn a_rotate_over_plaintext_is_refused_tls_required_and_nothing_is_issued() {
    let rig = Rig::new().await;
    let id = secure(&rig);
    let phone = rig.mint_device("iPhone");
    let mut admin = rig.unix(vec![], false).await;
    let pairing = pair_start_keyed(&mut admin, None).await;
    let mut plain = rig.device(&phone.token, &[], vec![]).await;
    assert_eq!(
        admin_error_reason(rotate_on(&mut plain, &pairing.code, None).await),
        "tls_required"
    );
    plain.sync().await;
    assert!(
        record(&rig, &phone.device_id)
            .get("pending_token_hash")
            .is_none(),
        "{}",
        record(&rig, &phone.device_id)
    );
    assert!(!plain.raw.iter().any(|r| r.contains("device_token_rotated")));
    // The refusal came first: the code was not looked at, used up or counted.
    let mut sock = tls_ws(rig.ws_port, id.pin(), None).await;
    pairing_hello(&mut sock).await;
    assert!(
        matches!(
            sock.pair_check(&pairing.code, None).await,
            ServerMsg::PairOffer { .. }
        ),
        "a plaintext rotate used the code up"
    );
}

#[tokio::test]
async fn a_rotate_over_tls_answers_that_connection_alone_and_the_old_token_works_until_the_new_one_is_used(
) {
    let rig = Rig::new().await;
    let id = secure(&rig);
    let phone = rig.mint_device("iPhone");
    let old = phone.token.clone();
    let mut admin = rig.unix(vec![], false).await;
    let mut conn = tls_device(&rig, id.pin(), &old, vec![]).await;
    let mut sibling = tls_device(&rig, id.pin(), &old, vec![]).await;

    let new = secure_with_a_local_code(&mut admin, &mut conn).await;
    assert_ne!(new, old);
    assert!(new.len() >= 32, "an unguessable token");
    // To that connection only.
    sibling.sync().await;
    assert!(
        !sibling
            .raw
            .iter()
            .any(|r| r.contains(&new) || r.contains("device_token_rotated")),
        "another connection heard the new token"
    );
    // On disk: its hash as pending, never the token; the current hash unchanged.
    let rec = record(&rig, &phone.device_id);
    assert_eq!(rec["pending_token_hash"], json!(token_hash(&new)), "{rec}");
    assert_eq!(rec["token_hash"], json!(token_hash(&old)), "{rec}");
    assert!(rec["pending_issued_at"].is_string(), "{rec}");
    assert!(!std::fs::read_to_string(&rig.registry_path)
        .unwrap()
        .contains(&new));

    // The old token keeps working, over either transport, as often as asked.
    plain_token_outcome(rig.ws_port, &old)
        .await
        .expect("old, plain");
    tls_token_outcome(rig.ws_port, id.pin(), &old)
        .await
        .expect("old, TLS");
    // The first use of the new one over TLS makes it the token...
    tls_token_outcome(rig.ws_port, id.pin(), &new)
        .await
        .expect("the new token");
    // ...and the old one unknown, never revoked (an older app would unpair).
    assert_eq!(
        plain_token_outcome(rig.ws_port, &old).await,
        Err("unknown".to_string())
    );
    assert_eq!(
        tls_token_outcome(rig.ws_port, id.pin(), &old).await,
        Err("unknown".to_string())
    );
    tls_token_outcome(rig.ws_port, id.pin(), &new)
        .await
        .expect("the new token, again");
    let rec = record(&rig, &phone.device_id);
    assert_eq!(rec["token_hash"], json!(token_hash(&new)), "{rec}");
    assert!(rec.get("pending_token_hash").is_none(), "{rec}");
    assert!(rec.get("pending_issued_at").is_none(), "{rec}");
}

#[tokio::test]
async fn a_thief_with_the_old_token_cannot_rotate_it_and_is_dead_once_the_real_device_secures_itself(
) {
    let rig = Rig::new().await;
    let id = secure(&rig);
    // Minted in the clear: its token is the one that may have been captured.
    let phone = rig.mint_device("iPhone");
    let mut admin = rig.unix(vec![], false).await;
    let pairing = pair_start_keyed(&mut admin, None).await;

    // The thief connects over TLS (it needs no pin) and asks to rotate with no
    // code, and with a guess.
    let mut thief = tls_device(&rig, id.pin(), &phone.token, vec![]).await;
    assert_eq!(
        admin_error_reason(rotate_on(&mut thief, "", None).await),
        "code_invalid"
    );
    assert_eq!(
        admin_error_reason(rotate_on(&mut thief, &wrong_code(&pairing.code), None).await),
        "code_invalid"
    );
    assert!(
        record(&rig, &phone.device_id)
            .get("pending_token_hash")
            .is_none(),
        "a refused rotation issued a token"
    );

    // The real device, with the code the operator brought up, secures itself.
    let mut device = tls_device(&rig, id.pin(), &phone.token, vec![]).await;
    let new = new_token(rotate_on(&mut device, &pairing.code, None).await);
    let real_new_token = tls_token_outcome(rig.ws_port, id.pin(), &new).await;
    let old_token = tls_token_outcome(rig.ws_port, id.pin(), &phone.token).await;
    assert_eq!(
        (real_new_token, old_token),
        (Ok(()), Err("unknown".to_string())),
        "the thief's token must be dead and the device's new one must work"
    );
}

/// `sat` relays a phone code; a thief with a phone's old token that rotates with
/// it five times is told `issuer_not_secure` each time, and the code is
/// neither used up nor counted against (five wrong tries would lock it out).
async fn assert_a_relayed_code_is_not_secure_enough(
    rig: &Rig,
    pin: &str,
    sat: &mut UplinkSat,
    what: &str,
) {
    let relayed = sat.pair_start().await;
    assert_eq!(relayed["type"], "device_pairing", "{what}: {relayed}");
    let code = relayed["code"].as_str().expect("a code").to_string();
    let phone = rig.mint_device(&format!("iPhone ({what})"));
    let mut thief = tls_device(rig, pin, &phone.token, vec![]).await;
    for n in 1..=ROTATE_LIMIT {
        assert_eq!(
            admin_error_reason(rotate_on(&mut thief, &code, None).await),
            "issuer_not_secure",
            "{what}: attempt {n}"
        );
    }
    assert!(
        record(rig, &phone.device_id)
            .get("pending_token_hash")
            .is_none(),
        "{what}: a token was issued"
    );
    let mut sock = tls_ws(rig.ws_port, pin, None).await;
    pairing_hello(&mut sock).await;
    assert!(
        matches!(
            sock.pair_check(&code, None).await,
            ServerMsg::PairOffer { .. }
        ),
        "{what}: the code was used up or locked out by a refusal that is neither"
    );
}

#[tokio::test]
async fn a_code_a_mac_relays_over_a_plaintext_uplink_is_issuer_not_secure_and_is_not_used_up() {
    let rig = Rig::new().await;
    let id = secure(&rig);
    // The Mac's token is secured, but this connection is in the clear.
    let (_, token) = enrol_satellite_as(
        &rig,
        "plain-mac",
        Egress::Personal,
        SatelliteAdmin::Full,
        true,
    );
    let mut sat = UplinkSat::connect(&rig, None, "plain-mac", Egress::Personal, &token).await;
    assert_a_relayed_code_is_not_secure_enough(&rig, id.pin(), &mut sat, "plaintext link").await;
}

#[tokio::test]
async fn a_code_a_mac_relays_with_a_token_that_is_not_secured_is_issuer_not_secure_and_is_not_used_up(
) {
    let rig = Rig::new().await;
    let id = secure(&rig);
    // Enrolled in the clear: its token may have been captured, whatever the
    // link it uses today.
    let (_, token) = enrol_satellite_as(
        &rig,
        "old-mac",
        Egress::Personal,
        SatelliteAdmin::Full,
        false,
    );
    let mut sat =
        UplinkSat::connect(&rig, Some(id.pin()), "old-mac", Egress::Personal, &token).await;
    assert_a_relayed_code_is_not_secure_enough(&rig, id.pin(), &mut sat, "unsecured token").await;
}

#[tokio::test]
async fn an_uplink_can_never_ask_for_a_satellite_enrolment_code() {
    let rig = Rig::new().await;
    let id = secure(&rig);
    let (_, token) = enrol_satellite_as(&rig, "kobe", Egress::Personal, SatelliteAdmin::Full, true);
    let mut sat = UplinkSat::connect(&rig, Some(id.pin()), "kobe", Egress::Personal, &token).await;
    let answer = sat.pair_start_for(Some("mars")).await;
    assert_eq!(answer["type"], "device_admin_error", "{answer}");
    assert_eq!(answer["reason"], "not_permitted_on_this_mac", "{answer}");
    // A phone code, at this level, is the one thing it may ask for.
    assert_eq!(sat.pair_start().await["type"], "device_pairing");
}

#[tokio::test]
async fn the_issuer_of_a_code_hears_secured_with_the_devices_name_and_the_code_is_gone() {
    let rig = Rig::new().await;
    let id = secure(&rig);
    let phone = rig.mint_device("Ada's iPhone");
    let mut admin = rig.unix(vec![], false).await;
    let pairing = pair_start_keyed(&mut admin, None).await;
    let mut conn = tls_device(&rig, id.pin(), &phone.token, vec![]).await;
    new_token(rotate_on(&mut conn, &pairing.code, None).await);

    match admin
        .outcome_of(&rig_pairing(&pairing), Duration::from_secs(2))
        .await
    {
        ServerMsg::DevicePairOutcome {
            outcome,
            name,
            kind,
            replaced,
            ..
        } => {
            assert_eq!(outcome, PairOutcomeKind::Secured);
            assert_eq!(name.as_deref(), Some("Ada's iPhone"));
            assert_eq!(kind, Some(DeviceKind::Iphone));
            assert!(!replaced);
        }
        _ => unreachable!(),
    }
    // Used up: no second device can pair with it, and no second rotation.
    let (reply, _) = rig
        .redeem(&pairing.code, "Someone", DeviceKind::Iphone, false)
        .await;
    assert!(
        matches!(
            reply,
            ServerMsg::PairRefused {
                reason: PairRefusedReason::Invalid
            }
        ),
        "{reply:?}"
    );
    assert_eq!(
        admin_error_reason(rotate_on(&mut conn, &pairing.code, None).await),
        "code_invalid"
    );
}

#[tokio::test]
async fn a_mac_relaying_a_code_over_a_secured_link_is_told_secured_and_the_code_is_gone() {
    let rig = Rig::new().await;
    let id = secure(&rig);
    let (_, token) = enrol_satellite_as(&rig, "kobe", Egress::Personal, SatelliteAdmin::Full, true);
    let mut sat = UplinkSat::connect(&rig, Some(id.pin()), "kobe", Egress::Personal, &token).await;
    let relayed = sat.pair_start().await;
    assert_eq!(relayed["type"], "device_pairing", "{relayed}");
    let code = relayed["code"].as_str().unwrap().to_string();
    let pairing_id = relayed["pairing_id"].as_str().unwrap().to_string();

    let phone = rig.mint_device("Ada's iPhone");
    let mut conn = tls_device(&rig, id.pin(), &phone.token, vec![]).await;
    let new = new_token(rotate_on(&mut conn, &code, None).await);

    let outcome = sat.outcome_of(&pairing_id).await;
    assert_eq!(outcome["outcome"], "secured", "{outcome}");
    assert_eq!(outcome["name"], "Ada's iPhone", "{outcome}");
    assert_eq!(outcome["kind"], "iphone", "{outcome}");
    assert_eq!(outcome["replaced"], false, "{outcome}");
    let (reply, _) = rig
        .redeem(&code, "Someone", DeviceKind::Iphone, false)
        .await;
    assert!(
        matches!(
            reply,
            ServerMsg::PairRefused {
                reason: PairRefusedReason::Invalid
            }
        ),
        "{reply:?}"
    );
    tls_token_outcome(rig.ws_port, id.pin(), &new)
        .await
        .expect("the new token");
}

// ── 8a. a device that holds Act signs the rotation ────────────────────────────

#[tokio::test]
async fn an_act_device_needs_the_proof_of_its_key_and_a_refused_proof_leaves_the_code_open() {
    let rig = Rig::new().await;
    let id = secure(&rig);
    let phone = act_phone(&rig, "Act iPhone");
    let device_id = phone.minted.device_id.clone();
    let mut admin = rig.unix(vec![], false).await;
    let pairing = pair_start_keyed(&mut admin, None).await;
    let mut conn = tls_device(&rig, id.pin(), &phone.minted.token, vec![]).await;

    // Right code, no proof.
    assert_eq!(
        admin_error_reason(rotate_on(&mut conn, &pairing.code, None).await),
        "proof_required"
    );
    // Right code, a proof that is not a signature at all; and one by another key.
    assert_eq!(
        admin_error_reason(rotate_on(&mut conn, &pairing.code, Some("!!not-a-signature!!")).await),
        "bad_proof"
    );
    let stranger = DeviceKey::new();
    assert_eq!(
        admin_error_reason(
            rotate_signed(&mut conn, &stranger, &device_id, id.pin(), &pairing.code).await
        ),
        "bad_proof"
    );
    // None of them used the code up: the right proof with it rotates.
    let new =
        new_token(rotate_signed(&mut conn, &phone.key, &device_id, id.pin(), &pairing.code).await);
    match admin
        .outcome_of(&rig_pairing(&pairing), Duration::from_secs(2))
        .await
    {
        ServerMsg::DevicePairOutcome { outcome, name, .. } => {
            assert_eq!(outcome, PairOutcomeKind::Secured);
            assert_eq!(name.as_deref(), Some("Act iPhone"));
        }
        _ => unreachable!(),
    }
    tls_token_outcome(rig.ws_port, id.pin(), &new)
        .await
        .expect("the new token");
}

#[tokio::test]
async fn a_proof_made_for_another_request_device_or_server_is_refused_bad_proof() {
    let rig = Rig::new().await;
    let id = secure(&rig);
    let phone = act_phone(&rig, "Act iPhone");
    let device_id = phone.minted.device_id.clone();
    let mut admin = rig.unix(vec![], false).await;
    let pairing = pair_start_keyed(&mut admin, None).await;
    let mut conn = tls_device(&rig, id.pin(), &phone.minted.token, vec![]).await;

    let rid = request_id();
    for (what, bytes) in [
        (
            "another request",
            rotate_message(&device_id, "some-other-request", id.pin()),
        ),
        (
            "another device",
            rotate_message("dev_someone_else", &rid, id.pin()),
        ),
        (
            "another server",
            rotate_message(&device_id, &rid, WRONG_PIN),
        ),
    ] {
        let proof = phone.key.sign(&bytes);
        assert_eq!(
            admin_error_reason(
                rotate_with_id(&mut conn, &rid, &pairing.code, Some(proof.as_str())).await
            ),
            "bad_proof",
            "{what}"
        );
    }
    // The same key over the right bytes, under the same request id.
    let proof = phone.key.sign(&rotate_message(&device_id, &rid, id.pin()));
    new_token(rotate_with_id(&mut conn, &rid, &pairing.code, Some(proof.as_str())).await);
}

#[tokio::test]
async fn a_device_without_act_ignores_a_proof() {
    let rig = Rig::new().await;
    let id = secure(&rig);
    let phone = rig.mint_device("iPhone");
    let mut admin = rig.unix(vec![], false).await;
    let pairing = pair_start_keyed(&mut admin, None).await;
    let mut conn = tls_device(&rig, id.pin(), &phone.token, vec![]).await;
    new_token(rotate_on(&mut conn, &pairing.code, Some("not-a-proof")).await);
}

// ── 8b. a satellite rotates with a code for its own host ──────────────────────

#[tokio::test]
async fn a_satellite_rotates_only_with_a_code_the_primary_started_for_its_own_host() {
    let rig = Rig::new().await;
    let id = secure(&rig);
    let (_, token) = enrol_satellite(&rig, "kobe", Egress::Personal);
    let mut admin = rig.unix(vec![], false).await;
    let for_mars = pair_start_keyed(&mut admin, Some("mars")).await;
    let for_a_phone = pair_start_keyed(&mut admin, None).await;
    let mut sat = UplinkSat::connect(&rig, Some(id.pin()), "kobe", Egress::Personal, &token).await;

    // Another host's enrolment code, and a phone's code: wrong codes for kobe.
    for (what, code) in [
        ("a code for another host", &for_mars.code),
        ("a phone's code", &for_a_phone.code),
    ] {
        let refused = sat.rotate(code, None).await;
        assert_eq!(refused["type"], "device_admin_error", "{what}: {refused}");
        assert_eq!(refused["reason"], "code_invalid", "{what}: {refused}");
    }

    // A code for kobe (the host name is matched without regard to case).
    let for_kobe = pair_start_keyed(&mut admin, Some("Kobe")).await;
    let answer = sat.rotate(&for_kobe.code, None).await;
    assert_eq!(answer["type"], "device_token_rotated", "{answer}");
    match admin
        .outcome_of(&rig_pairing(&for_kobe), Duration::from_secs(2))
        .await
    {
        ServerMsg::DevicePairOutcome {
            outcome,
            name,
            kind,
            ..
        } => {
            assert_eq!(outcome, PairOutcomeKind::Secured);
            assert_eq!(name.as_deref(), Some("kobe"), "the satellite's own name");
            assert_eq!(kind, Some(DeviceKind::Satellite));
        }
        _ => unreachable!(),
    }
}

#[tokio::test]
async fn a_code_of_the_wrong_class_counts_as_a_wrong_try_and_five_lock_the_code_out() {
    let rig = Rig::new().await;
    let id = secure(&rig);
    let phone = rig.mint_device("iPhone");
    let mut admin = rig.unix(vec![], false).await;
    let satellite_code = pair_start_keyed(&mut admin, Some("kobe")).await;
    let mut conn = tls_device(&rig, id.pin(), &phone.token, vec![]).await;
    // A phone with a satellite's code: `code_invalid`, five times.
    for n in 1..=5 {
        assert_eq!(
            admin_error_reason(rotate_on(&mut conn, &satellite_code.code, None).await),
            "code_invalid",
            "attempt {n}"
        );
    }
    match admin
        .outcome_of(&rig_pairing(&satellite_code), Duration::from_secs(2))
        .await
    {
        ServerMsg::DevicePairOutcome { outcome, .. } => {
            assert_eq!(outcome, PairOutcomeKind::LockedOut)
        }
        _ => unreachable!(),
    }
}

#[tokio::test]
async fn a_code_that_expired_is_refused_code_expired() {
    let rig = Rig::with_ttl(Duration::from_millis(300)).await;
    let id = secure(&rig);
    let phone = rig.mint_device("iPhone");
    let mut admin = rig.unix(vec![], false).await;
    let pairing = pair_start_keyed(&mut admin, None).await;
    // The issuer is told when it expires: no sleeping on the clock here.
    match admin
        .outcome_of(&rig_pairing(&pairing), Duration::from_secs(5))
        .await
    {
        ServerMsg::DevicePairOutcome { outcome, .. } => {
            assert_eq!(outcome, PairOutcomeKind::Expired)
        }
        _ => unreachable!(),
    }
    let mut conn = tls_device(&rig, id.pin(), &phone.token, vec![]).await;
    assert_eq!(
        admin_error_reason(rotate_on(&mut conn, &pairing.code, None).await),
        "code_expired"
    );
}

// ── 8c. who may ask, in what order, and how often ─────────────────────────────

#[test]
fn the_rotation_limit_is_five_an_hour() {
    assert_eq!(ROTATE_LIMIT, 5);
    assert_eq!(ROTATE_WINDOW, Duration::from_secs(60 * 60));
}

#[tokio::test]
async fn the_sixth_rotate_request_in_an_hour_is_rate_limited_and_the_window_slides() {
    let rig = Rig::new().await;
    let phone = rig.mint_device("iPhone");
    let other = rig.mint_device("Other iPhone");
    let t = Instant::now();
    let reason = |m: ServerMsg| admin_error_reason(m);

    // Every request counts, whatever its outcome: here, five wrong codes.
    for n in 1..=ROTATE_LIMIT {
        assert_eq!(
            reason(hub_rotate(
                &rig,
                &phone.device_id,
                &phone.token,
                true,
                "",
                None,
                t
            )),
            "code_invalid",
            "request {n}"
        );
    }
    assert_eq!(
        reason(hub_rotate(
            &rig,
            &phone.device_id,
            &phone.token,
            true,
            "",
            None,
            t + Duration::from_secs(10)
        )),
        "rate_limited"
    );
    // A request the limit itself refused is not counted: pile some on.
    for _ in 0..20 {
        assert_eq!(
            reason(hub_rotate(
                &rig,
                &phone.device_id,
                &phone.token,
                true,
                "",
                None,
                t + Duration::from_secs(30 * 60)
            )),
            "rate_limited"
        );
    }
    // Another device has its own allowance.
    assert_eq!(
        reason(hub_rotate(
            &rig,
            &other.device_id,
            &other.token,
            true,
            "",
            None,
            t
        )),
        "code_invalid"
    );
    // Just inside the hour: still limited. Past it: allowed again, though
    // the refused requests above fall inside the window.
    assert_eq!(
        reason(hub_rotate(
            &rig,
            &phone.device_id,
            &phone.token,
            true,
            "",
            None,
            t + ROTATE_WINDOW - Duration::from_secs(1)
        )),
        "rate_limited"
    );
    assert_eq!(
        reason(hub_rotate(
            &rig,
            &phone.device_id,
            &phone.token,
            true,
            "",
            None,
            t + ROTATE_WINDOW + Duration::from_secs(1)
        )),
        "code_invalid"
    );
}

#[tokio::test]
async fn a_request_refused_for_plaintext_or_a_replaced_token_does_not_count_toward_the_limit() {
    let rig = Rig::new().await;
    let phone = rig.mint_device("iPhone");
    let t = Instant::now();
    for _ in 0..10 {
        assert_eq!(
            admin_error_reason(hub_rotate(
                &rig,
                &phone.device_id,
                &phone.token,
                false,
                "",
                None,
                t
            )),
            "tls_required"
        );
        assert_eq!(
            admin_error_reason(hub_rotate(
                &rig,
                &phone.device_id,
                "a token that is not the current one",
                true,
                "",
                None,
                t
            )),
            "token_not_current"
        );
    }
    for n in 1..=ROTATE_LIMIT {
        assert_eq!(
            admin_error_reason(hub_rotate(
                &rig,
                &phone.device_id,
                &phone.token,
                true,
                "",
                None,
                t
            )),
            "code_invalid",
            "request {n}: the refusals before the limit were counted"
        );
    }
}

#[tokio::test]
async fn the_checks_answer_in_order_tls_then_the_current_token_then_the_rate() {
    let rig = Rig::new().await;
    let phone = rig.mint_device("iPhone");
    let t = Instant::now();
    // Not TLS, and not the current token, and (below) over the limit: TLS first.
    assert_eq!(
        admin_error_reason(hub_rotate(
            &rig,
            &phone.device_id,
            "not current",
            false,
            "123456",
            None,
            t
        )),
        "tls_required"
    );
    assert_eq!(
        admin_error_reason(hub_rotate(
            &rig,
            &phone.device_id,
            "not current",
            true,
            "123456",
            None,
            t
        )),
        "token_not_current"
    );
    for _ in 0..ROTATE_LIMIT {
        let _ = hub_rotate(&rig, &phone.device_id, &phone.token, true, "", None, t);
    }
    // Over the limit: a stale token is still told so, before the rate.
    assert_eq!(
        admin_error_reason(hub_rotate(
            &rig,
            &phone.device_id,
            "not current",
            true,
            "123456",
            None,
            t
        )),
        "token_not_current"
    );
    assert_eq!(
        admin_error_reason(hub_rotate(
            &rig,
            &phone.device_id,
            &phone.token,
            false,
            "123456",
            None,
            t
        )),
        "tls_required"
    );
    assert_eq!(
        admin_error_reason(hub_rotate(
            &rig,
            &phone.device_id,
            &phone.token,
            true,
            "123456",
            None,
            t
        )),
        "rate_limited"
    );
}

#[tokio::test]
async fn an_act_devices_proof_is_judged_before_its_code_and_after_the_rate() {
    let rig = Rig::new().await;
    let phone = act_phone(&rig, "Act iPhone");
    let token = &phone.minted.token;
    let device_id = &phone.minted.device_id;
    let t = Instant::now();
    // A wrong code with no proof, and with a junk one: the proof is what is
    // wrong first (so a bad proof can never use a code up).
    assert_eq!(
        admin_error_reason(hub_rotate(&rig, device_id, token, true, "000000", None, t)),
        "proof_required"
    );
    assert_eq!(
        admin_error_reason(hub_rotate(
            &rig,
            device_id,
            token,
            true,
            "000000",
            Some("junk"),
            t
        )),
        "bad_proof"
    );
    for _ in 0..(ROTATE_LIMIT - 2) {
        let _ = hub_rotate(&rig, device_id, token, true, "000000", None, t);
    }
    assert_eq!(
        admin_error_reason(hub_rotate(&rig, device_id, token, true, "000000", None, t)),
        "rate_limited",
        "the limit comes before the proof"
    );
}

#[tokio::test]
async fn a_rotate_from_a_connection_admitted_on_a_replaced_token_is_refused_token_not_current() {
    let rig = Rig::new().await;
    let phone = rig.mint_device("iPhone");
    let mut admin = rig.unix(vec![], false).await;
    let pairing = pair_start_keyed(&mut admin, None).await;
    // The device's token is replaced (a pending one is presented over TLS)...
    let new = rig
        .registry
        .rotate_token_at(&phone.device_id, Utc::now())
        .unwrap();
    assert_eq!(
        rig.registry.validate_at(&new, Utc::now(), true),
        nostromo::ipc::devices::TokenCheck::Active {
            id: phone.device_id.clone()
        }
    );
    // ...and a session that was admitted before that asks to rotate: refused,
    // even with a good code (which it does not use up).
    let t = Instant::now();
    assert_eq!(
        admin_error_reason(hub_rotate(
            &rig,
            &phone.device_id,
            &phone.token,
            true,
            &pairing.code,
            None,
            t
        )),
        "token_not_current"
    );
    // The session on the new token may, with the same code.
    assert!(matches!(
        hub_rotate(&rig, &phone.device_id, &new, true, &pairing.code, None, t),
        ServerMsg::DeviceTokenRotated { .. }
    ));
}

// ── 8d. what happens to the token a rotation replaces ─────────────────────────

#[tokio::test]
async fn a_live_session_on_the_old_token_is_closed_4002_with_no_unauthorized_when_the_new_one_is_used(
) {
    let rig = Rig::new().await;
    let id = secure(&rig);
    let phone = rig.mint_device("iPhone");
    let mut admin = rig.unix(vec![], false).await;
    let mut thief = tls_device(&rig, id.pin(), &phone.token, vec![]).await;
    let mut thief_in_the_clear = rig.device(&phone.token, &[], vec![]).await;
    let mut real = tls_device(&rig, id.pin(), &phone.token, vec![]).await;
    let new = secure_with_a_local_code(&mut admin, &mut real).await;

    // Until the new token is used, the sessions on the old one carry on.
    thief.sync().await;
    thief_in_the_clear.sync().await;
    assert_eq!((thief.closed, thief_in_the_clear.closed), (None, None));

    let mut promoted = tls_device(&rig, id.pin(), &new, vec![]).await;
    for (what, conn) in [
        ("the thief over TLS", &mut thief),
        ("the thief in the clear", &mut thief_in_the_clear),
        ("the real device's own old session", &mut real),
    ] {
        assert_eq!(
            conn.expect_close_within(READ_TIMEOUT).await,
            Some(CLOSE_TOKEN_REPLACED),
            "{what}"
        );
        assert!(
            !conn.raw.iter().any(|r| r.contains("unauthorized")),
            "{what} was told Unauthorized, which a device reads as unpaired: {:?}",
            conn.raw
        );
    }
    // The session on the new token is untouched.
    promoted.sync().await;
    assert_eq!(promoted.closed, None);
    assert_eq!(
        CLOSE_TOKEN_REPLACED,
        nostromo::ipc::ws::CLOSE_TOKEN_REPLACED
    );
}

/// Hold the FIRST paired connection of this rig at the admission gate (after
/// the upgrade accepted its token, before it watches the registry) until the
/// test releases it; every later connection passes straight through. Returns
/// `(reached, release)`: `reached` is notified when the first connection is
/// held, and `release.notify_one()` lets it go. No sleeps, no clock.
fn hold_the_first_connection_at_the_gate(rig: &Rig) -> (Arc<Notify>, Arc<Notify>) {
    let reached = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let arrivals = Arc::new(AtomicUsize::new(0));
    let gate: AdmissionGate = {
        let (reached, release) = (Arc::clone(&reached), Arc::clone(&release));
        Arc::new(move || {
            let first = arrivals.fetch_add(1, Ordering::SeqCst) == 0;
            let (reached, release) = (Arc::clone(&reached), Arc::clone(&release));
            Box::pin(async move {
                if first {
                    reached.notify_one();
                    release.notified().await;
                }
            })
        })
    };
    rig.hub.set_admission_gate(gate);
    (reached, release)
}

async fn wait_for(what: &str, n: &Notify) {
    tokio::time::timeout(READ_TIMEOUT, n.notified())
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {what}"));
}

#[tokio::test]
async fn a_connection_whose_token_is_promoted_after_its_upgrade_but_before_it_is_admitted_is_closed_4002_with_no_unauthorized(
) {
    let rig = Rig::new().await;
    let id = secure(&rig);
    let phone = rig.mint_device("iPhone");
    let (reached, release) = hold_the_first_connection_at_the_gate(&rig);

    // The old token is accepted at the upgrade; the connection is held just
    // before it starts watching for changes to the device's token.
    let mut old = tls_ws(rig.ws_port, id.pin(), Some(&phone.token)).await;
    wait_for("the old connection to reach the gate", &reached).await;

    // In that window the device's pending token is used over TLS: promoted.
    let pending = rig
        .registry
        .rotate_token_at(&phone.device_id, Utc::now())
        .expect("a rotation");
    let mut promoted = tls_device(&rig, id.pin(), &pending, vec![]).await;
    assert!(
        rig.registry
            .is_current_token(&phone.device_id, &token_hash(&pending)),
        "the pending token was not promoted"
    );

    release.notify_one();
    assert_eq!(
        old.expect_close_within(READ_TIMEOUT).await,
        Some(CLOSE_TOKEN_REPLACED),
        "a connection on a token replaced before it was admitted must be closed like the rest"
    );
    assert!(
        !old.raw.iter().any(|r| r.contains("unauthorized")),
        "told Unauthorized, which a device reads as unpaired: {:?}",
        old.raw
    );
    // The session on the new token is untouched.
    promoted.sync().await;
    assert_eq!(promoted.closed, None);
}

#[tokio::test]
async fn a_connection_held_at_the_gate_is_admitted_when_its_token_is_still_current() {
    let rig = Rig::new().await;
    let id = secure(&rig);
    let phone = rig.mint_device("iPhone");
    let (reached, release) = hold_the_first_connection_at_the_gate(&rig);

    let mut conn = tls_ws(rig.ws_port, id.pin(), Some(&phone.token)).await;
    wait_for("the connection to reach the gate", &reached).await;
    // A rotation that has been asked for but not used does not touch the
    // token in force.
    rig.registry
        .rotate_token_at(&phone.device_id, Utc::now())
        .expect("a rotation");
    release.notify_one();

    conn.handshake(&[], vec![], false).await;
    conn.sync().await;
    assert_eq!(conn.closed, None);
    assert!(
        !conn.raw.iter().any(|r| r.contains("unauthorized")),
        "{:?}",
        conn.raw
    );
}

#[tokio::test]
async fn a_device_revoked_while_held_at_the_gate_is_told_it_is_revoked_not_that_its_token_was_replaced(
) {
    let rig = Rig::new().await;
    let id = secure(&rig);
    let phone = rig.mint_device("iPhone");
    let (reached, release) = hold_the_first_connection_at_the_gate(&rig);

    let mut conn = tls_ws(rig.ws_port, id.pin(), Some(&phone.token)).await;
    wait_for("the connection to reach the gate", &reached).await;
    rig.registry
        .revoke(
            &phone.device_id,
            nostromo::ipc::devices::RevokedBy::Operator,
        )
        .expect("revoked");
    release.notify_one();

    assert_eq!(
        conn.expect_close_within(READ_TIMEOUT).await,
        Some(CLOSE_UNAUTHORIZED)
    );
    assert!(
        conn.raw.iter().any(|r| r.contains(r#""reason":"revoked""#)),
        "{:?}",
        conn.raw
    );
}

#[tokio::test]
async fn a_pending_token_presented_over_plaintext_is_answered_unknown_dropped_and_never_promoted() {
    let rig = Rig::new().await;
    let id = secure(&rig);
    let phone = rig.mint_device("iPhone");
    let mut admin = rig.unix(vec![], false).await;
    let mut conn = tls_device(&rig, id.pin(), &phone.token, vec![]).await;
    let pending = secure_with_a_local_code(&mut admin, &mut conn).await;

    // It crossed the network in the clear: answered like any unknown token.
    let (frames, closed) = denial(rig.ws_port, None, &pending).await;
    assert_eq!(closed, Some(CLOSE_UNAUTHORIZED));
    assert_eq!(frames.len(), 1, "{frames:?}");
    assert_eq!(
        serde_json::from_str::<Value>(&frames[0]).unwrap(),
        json!({"type": "unauthorized", "reason": "unknown"})
    );
    // The old token is still the token; the pending one is gone for good.
    let rec = record(&rig, &phone.device_id);
    assert_eq!(rec["token_hash"], json!(token_hash(&phone.token)), "{rec}");
    assert!(rec.get("pending_token_hash").is_none(), "{rec}");
    tls_token_outcome(rig.ws_port, id.pin(), &phone.token)
        .await
        .expect("the old token still works");
    assert_eq!(
        tls_token_outcome(rig.ws_port, id.pin(), &pending).await,
        Err("unknown".to_string()),
        "a pending token that crossed the network in the clear was promoted"
    );
    assert!(
        warned_about(&phone.device_id),
        "no warning about a rotated token seen in the clear"
    );
    assert!(
        !captured_logs().contains(&pending),
        "the pending token was logged"
    );
}

#[tokio::test]
async fn a_replaced_token_is_answered_exactly_like_an_unknown_one_and_flags_the_device_without_revoking_it(
) {
    let rig = Rig::new().await;
    let id = secure(&rig);
    let phone = rig.mint_device("iPhone");
    let mut admin = rig.unix(vec![Topic::Devices], false).await;
    let mut real = tls_device(&rig, id.pin(), &phone.token, vec![]).await;
    let new = secure_with_a_local_code(&mut admin, &mut real).await;
    tls_token_outcome(rig.ws_port, id.pin(), &new)
        .await
        .expect("the new token is promoted");

    // The old token, over TLS and over plaintext, is answered exactly like a
    // token nobody was ever issued: the same frames, the same close code.
    let never = "this-token-was-never-issued-0123456789abcdefg";
    for pin in [Some(id.pin()), None] {
        let (never_frames, never_close) = denial(rig.ws_port, pin, never).await;
        let (old_frames, old_close) = denial(rig.ws_port, pin, &phone.token).await;
        assert_eq!(old_frames, never_frames, "pin: {}", pin.is_some());
        assert_eq!(old_close, never_close);
        assert_eq!(old_close, Some(CLOSE_UNAUTHORIZED));
        assert!(
            old_frames
                .iter()
                .any(|f| f.contains(r#""reason":"unknown""#)),
            "{old_frames:?}"
        );
    }

    // It is flagged on the device list and in the `devices` broadcast, still
    // active, and the real device is unaffected.
    admin
        .next_matching("a devices frame carrying the flag", |m| {
            matches!(m, ServerMsg::Devices { devices, .. }
                if devices.iter().any(|d| d.old_token_seen_at.is_some()))
        })
        .await;
    let (devices, _) = admin.device_list().await;
    let row = named(&devices, "iPhone");
    assert!(row.old_token_seen_at.is_some(), "{row:?}");
    assert_eq!(row.revoked_at, None);
    assert_eq!(
        rig.registry.standing(&phone.device_id),
        Some(DeviceStanding::Active)
    );
    assert!(record(&rig, &phone.device_id)["old_token_seen_at"].is_string());
    let listed = admin
        .raw
        .iter()
        .rev()
        .find(|r| r.contains("\"devices\"") && r.contains("old_token_seen_at"));
    assert!(listed.is_some(), "the devices frame never carried the flag");
    tls_token_outcome(rig.ws_port, id.pin(), &new)
        .await
        .expect("the real device's token still works");

    // A warning with the device, and neither the token nor its hash.
    assert!(
        warned_about(&phone.device_id),
        "no warning about the replaced token"
    );
    let logs = captured_logs();
    for secret in [
        phone.token.clone(),
        token_hash(&phone.token),
        new,
        token_hash(never),
    ] {
        assert!(!logs.contains(&secret), "a token or its hash was logged");
    }
}

/// How many `Devices` frames carrying a replaced-token flag `conn` holds unread.
fn flagged_devices_frames(conn: &Conn) -> usize {
    conn.inbox
        .iter()
        .filter(|m| {
            matches!(m, ServerMsg::Devices { devices, .. }
                if devices.iter().any(|d| d.old_token_seen_at.is_some()))
        })
        .count()
}

#[tokio::test]
async fn a_replaced_token_presented_over_and_over_flags_and_announces_the_device_once() {
    let rig = Rig::new().await;
    let id = secure(&rig);
    let phone = rig.mint_device("iPhone");
    let mut admin = rig.unix(vec![Topic::Devices], false).await;
    let mut real = tls_device(&rig, id.pin(), &phone.token, vec![]).await;
    let new = secure_with_a_local_code(&mut admin, &mut real).await;
    tls_token_outcome(rig.ws_port, id.pin(), &new)
        .await
        .expect("the new token is promoted");

    // The first sighting is announced.
    let never = "this-token-was-never-issued-0123456789abcdefg";
    let (first_frames, _) = denial(rig.ws_port, None, &phone.token).await;
    admin
        .next_matching("a devices frame carrying the flag", |m| {
            matches!(m, ServerMsg::Devices { devices, .. }
                if devices.iter().any(|d| d.old_token_seen_at.is_some()))
        })
        .await;
    let flagged_at = record(&rig, &phone.device_id)["old_token_seen_at"].clone();
    assert!(flagged_at.is_string(), "{flagged_at}");
    admin.take_all();

    // The next five, in the same minute, from the thief or the real device,
    // over either transport, are answered the same and announce nothing.
    for pin in [None, Some(id.pin()), None, Some(id.pin()), None] {
        let (frames, closed) = denial(rig.ws_port, pin, &phone.token).await;
        assert_eq!(closed, Some(CLOSE_UNAUTHORIZED));
        assert_eq!(frames.len(), first_frames.len(), "{frames:?}");
        let (never_frames, _) = denial(rig.ws_port, pin, never).await;
        assert_eq!(frames, never_frames);
    }
    admin.sync().await;
    assert_eq!(
        flagged_devices_frames(&admin),
        0,
        "a replaced token seen again within the minute was broadcast again"
    );
    assert_eq!(
        record(&rig, &phone.device_id)["old_token_seen_at"],
        flagged_at,
        "the sighting time moved within the minute"
    );
}

/// Use up the unauthenticated upgrade allowance of this machine's address with
/// tokens nobody was ever issued (they change nothing in the registry), until
/// the listener answers 429.
async fn exhaust_the_upgrade_allowance(port: u16) {
    for _ in 0..60 {
        match Conn::try_ws(
            port,
            Some("this-token-was-never-issued-0123456789abcdefg"),
            "/",
        )
        .await
        {
            Ok(mut conn) => {
                let _ = conn
                    .try_send_text(serde_json::to_string(&Conn::hello(&[], false)).unwrap())
                    .await;
                conn.expect_close().await;
            }
            Err(WsError::Http(resp)) => {
                assert_eq!(resp.status().as_u16(), 429);
                return;
            }
            Err(other) => panic!("unexpected failure of an upgrade: {other:?}"),
        }
    }
    panic!("sixty unauthenticated upgrades from one address were never limited");
}

#[tokio::test]
async fn an_address_over_the_unauthenticated_limit_is_answered_429_before_a_replaced_token_is_looked_at(
) {
    let rig = Rig::new().await;
    let id = secure(&rig);
    let phone = rig.mint_device("iPhone");
    let mut admin = rig.unix(vec![Topic::Devices], false).await;
    let mut real = tls_device(&rig, id.pin(), &phone.token, vec![]).await;
    let new = secure_with_a_local_code(&mut admin, &mut real).await;
    tls_token_outcome(rig.ws_port, id.pin(), &new)
        .await
        .expect("the new token is promoted");
    admin
        .next_matching("the promotion's devices frame", |m| {
            matches!(m, ServerMsg::Devices { devices, .. }
                if devices.iter().any(|d| d.name == "iPhone" && d.token_secured))
        })
        .await;
    assert!(record(&rig, &phone.device_id)
        .get("old_token_seen_at")
        .is_none());

    exhaust_the_upgrade_allowance(rig.ws_port).await;
    admin.take_all();
    let file_before = std::fs::read(&rig.registry_path).unwrap();

    // The replaced token, and one nobody was issued, from the blocked address:
    // the same 429, byte for byte.
    let never = "this-token-was-never-issued-0123456789abcdefg";
    let old_raw = plain_exchange_raw(rig.ws_port, &upgrade_request(Some(&phone.token))).await;
    let never_raw = plain_exchange_raw(rig.ws_port, &upgrade_request(Some(never))).await;
    assert!(
        String::from_utf8_lossy(&old_raw).starts_with("HTTP/1.1 429"),
        "{}",
        String::from_utf8_lossy(&old_raw)
    );
    assert_eq!(old_raw, never_raw);
    let over = Conn::try_ws(rig.ws_port, Some(&phone.token), "/")
        .await
        .err()
        .expect("served although the address is over the limit");
    assert!(
        matches!(&over, WsError::Http(r) if r.status().as_u16() == 429),
        "{over:?}"
    );

    // The token was never looked at: nothing written, nothing flagged, nothing
    // broadcast, no warning.
    assert_eq!(
        std::fs::read(&rig.registry_path).unwrap(),
        file_before,
        "devices.json was written for a request that was answered 429"
    );
    assert!(record(&rig, &phone.device_id)
        .get("old_token_seen_at")
        .is_none());
    assert!(rig
        .registry
        .summaries(|_| false)
        .0
        .iter()
        .all(|d| d.old_token_seen_at.is_none()));
    admin.sync().await;
    assert_eq!(
        flagged_devices_frames(&admin),
        0,
        "a Devices frame was broadcast for a request that was answered 429"
    );
    assert!(
        !warned_about(&phone.device_id),
        "the replaced token was noticed although the address was over the limit"
    );
}

#[tokio::test]
async fn an_authenticated_connection_from_an_address_over_the_limit_is_answered_429_like_a_watch() {
    let rig = Rig::new().await;
    let phone = rig.mint_device("iPhone");
    exhaust_the_upgrade_allowance(rig.ws_port).await;
    let over = Conn::try_ws(rig.ws_port, Some(&phone.token), "/")
        .await
        .err()
        .expect("served although the address is over the limit");
    assert!(
        matches!(&over, WsError::Http(r) if r.status().as_u16() == 429),
        "{over:?}"
    );
}

#[tokio::test]
async fn a_replaced_pending_token_is_refused_like_an_unknown_one_and_the_next_rotation_clears_the_flag(
) {
    let rig = Rig::new().await;
    let id = secure(&rig);
    let phone = rig.mint_device("iPhone");
    let mut admin = rig.unix(vec![], false).await;
    let mut conn = tls_device(&rig, id.pin(), &phone.token, vec![]).await;
    let first = secure_with_a_local_code(&mut admin, &mut conn).await;
    let second = secure_with_a_local_code(&mut admin, &mut conn).await;
    assert_ne!(first, second);

    let never = "this-token-was-never-issued-0123456789abcdefg";
    let (never_frames, never_close) = denial(rig.ws_port, Some(id.pin()), never).await;
    let (first_frames, first_close) = denial(rig.ws_port, Some(id.pin()), &first).await;
    assert_eq!((first_frames, first_close), (never_frames, never_close));
    assert!(record(&rig, &phone.device_id)["old_token_seen_at"].is_string());
    tls_token_outcome(rig.ws_port, id.pin(), &phone.token)
        .await
        .expect("the current token is unaffected");

    // A successful rotation clears the flag.
    secure_with_a_local_code(&mut admin, &mut conn).await;
    assert!(
        record(&rig, &phone.device_id)
            .get("old_token_seen_at")
            .is_none(),
        "{}",
        record(&rig, &phone.device_id)
    );
    tls_token_outcome(rig.ws_port, id.pin(), &second)
        .await
        .expect_err("the second pending token was replaced by the third");
}

#[tokio::test]
async fn a_second_rotate_replaces_the_first_pending_token() {
    let rig = Rig::new().await;
    let id = secure(&rig);
    let phone = rig.mint_device("iPhone");
    let mut admin = rig.unix(vec![], false).await;
    let mut conn = tls_device(&rig, id.pin(), &phone.token, vec![]).await;
    let first = secure_with_a_local_code(&mut admin, &mut conn).await;
    let second = secure_with_a_local_code(&mut admin, &mut conn).await;
    assert_ne!(first, second);

    assert_eq!(
        tls_token_outcome(rig.ws_port, id.pin(), &first).await,
        Err("unknown".to_string())
    );
    tls_token_outcome(rig.ws_port, id.pin(), &phone.token)
        .await
        .expect("the old token, still");
    tls_token_outcome(rig.ws_port, id.pin(), &second)
        .await
        .expect("the second token");
    assert_eq!(
        tls_token_outcome(rig.ws_port, id.pin(), &phone.token).await,
        Err("unknown".to_string())
    );
}

#[tokio::test]
async fn a_rotated_token_unused_for_a_day_is_dropped_and_the_old_one_still_works() {
    let rig = Rig::new().await;
    let id = secure(&rig);
    let stale = rig.mint_device("Stale iPhone");
    let fresh = rig.mint_device("Fresh iPhone");
    let now = Utc::now();
    let stale_new = rig
        .registry
        .rotate_token_at(&stale.device_id, now - chrono::Duration::hours(25))
        .unwrap();
    let fresh_new = rig
        .registry
        .rotate_token_at(&fresh.device_id, now - chrono::Duration::hours(23))
        .unwrap();

    assert_eq!(
        tls_token_outcome(rig.ws_port, id.pin(), &stale_new).await,
        Err("unknown".to_string())
    );
    tls_token_outcome(rig.ws_port, id.pin(), &stale.token)
        .await
        .expect("the old token outlives a dropped rotation");
    // Dropped, not replaced: presenting it did not flag the device.
    assert!(record(&rig, &stale.device_id)
        .get("old_token_seen_at")
        .is_none());
    // Control: 23 hours is within the day.
    tls_token_outcome(rig.ws_port, id.pin(), &fresh_new)
        .await
        .expect("a rotation 23 hours old is still good");
}

#[tokio::test]
async fn a_revoke_ends_the_old_the_pending_and_the_replaced_token_together() {
    let rig = Rig::new().await;
    let id = secure(&rig);
    let phone = rig.mint_device("iPhone");
    let mut admin = rig.unix(vec![], false).await;
    let mut conn = tls_device(&rig, id.pin(), &phone.token, vec![]).await;
    let replaced = secure_with_a_local_code(&mut admin, &mut conn).await;
    tls_token_outcome(rig.ws_port, id.pin(), &replaced)
        .await
        .expect("promoted");
    // The old token is now replaced; show it once so the device is flagged.
    let _ = tls_token_outcome(rig.ws_port, id.pin(), &phone.token).await;
    assert!(record(&rig, &phone.device_id)["old_token_seen_at"].is_string());
    let mut conn = tls_device(&rig, id.pin(), &replaced, vec![]).await;
    let pending = secure_with_a_local_code(&mut admin, &mut conn).await;

    assert!(matches!(
        admin.revoke(&phone.device_id).await,
        ServerMsg::DeviceRevoked { .. }
    ));
    assert_eq!(
        plain_token_outcome(rig.ws_port, &replaced).await,
        Err("revoked".to_string())
    );
    for (what, token) in [
        ("the pending one", &pending),
        ("the replaced one", &phone.token),
    ] {
        assert!(
            tls_token_outcome(rig.ws_port, id.pin(), token)
                .await
                .is_err(),
            "{what} outlived the revoke"
        );
    }
    let rec = record(&rig, &phone.device_id);
    for key in [
        "pending_token_hash",
        "superseded_token_hashes",
        "old_token_seen_at",
    ] {
        assert!(rec.get(key).is_none(), "{key} outlived the revoke: {rec}");
    }
}

#[tokio::test]
async fn a_phone_rotates_only_its_own_token() {
    let rig = Rig::new().await;
    let id = secure(&rig);
    let mine = rig.mint_device("Ada's iPhone");
    let theirs = rig.mint_device("Bo's iPhone");
    let mut admin = rig.unix(vec![], false).await;
    let mut conn = tls_device(&rig, id.pin(), &mine.token, vec![]).await;
    let new = secure_with_a_local_code(&mut admin, &mut conn).await;

    assert!(record(&rig, &theirs.device_id)
        .get("pending_token_hash")
        .is_none());
    assert_eq!(
        record(&rig, &mine.device_id)["pending_token_hash"],
        json!(token_hash(&new))
    );
    tls_token_outcome(rig.ws_port, id.pin(), &new)
        .await
        .unwrap();
    assert_eq!(
        rig.registry.validate(&new),
        nostromo::ipc::devices::TokenCheck::Active {
            id: mine.device_id.clone()
        }
    );
    tls_token_outcome(rig.ws_port, id.pin(), &theirs.token)
        .await
        .expect("another device's token is untouched");
}

#[tokio::test]
async fn a_watch_cannot_rotate_its_token() {
    let rig = Rig::new().await;
    let id = secure(&rig);
    let watch = mint_watch(&rig, "Watch");
    // It has no WebSocket to ask on...
    assert_eq!(
        tls_token_outcome(rig.ws_port, id.pin(), &watch.token).await,
        Err("not_paired".to_string())
    );
    // ...and the registry will not rotate a watch's token for anyone.
    assert!(rig
        .registry
        .rotate_token_at(&watch.device_id, Utc::now())
        .is_err());
    assert!(record(&rig, &watch.device_id)
        .get("pending_token_hash")
        .is_none());
    let snap = tls_exchange(
        rig.ws_port,
        id.pin(),
        &post(SNAPSHOT, Some(&watch.token), "{}"),
    )
    .await;
    assert_eq!(snap.status, 200, "its token still works: {}", snap.text());
}

#[tokio::test]
async fn a_satellite_rotates_its_own_token_over_tls_and_is_refused_over_plaintext() {
    let rig = Rig::new().await;
    let id = secure(&rig);
    let (sat_id, token) = enrol_satellite(&rig, "kobe", Egress::Personal);
    let mut admin = rig.unix(vec![], false).await;
    let rig_ref = &rig;
    let gone = move || !rig_ref.hub.router().is_connected("kobe");

    let mut plain = UplinkSat::connect(&rig, None, "kobe", Egress::Personal, &token).await;
    let refused = plain.rotate("123456", None).await;
    assert_eq!(refused["type"], "device_admin_error", "{refused}");
    assert_eq!(refused["reason"], "tls_required", "{refused}");
    plain.close().await;
    Rig::wait_until("the plaintext uplink to go", gone).await;

    let code = pair_start_keyed(&mut admin, Some("kobe")).await.code;
    let mut sat = UplinkSat::connect(&rig, Some(id.pin()), "kobe", Egress::Personal, &token).await;
    let answer = sat.rotate(&code, None).await;
    assert_eq!(answer["type"], "device_token_rotated", "{answer}");
    let new = answer["token"].as_str().expect("a token").to_string();
    assert_ne!(new, token);
    assert_eq!(
        record(&rig, &sat_id)["pending_token_hash"],
        json!(token_hash(&new))
    );
    sat.close().await;
    Rig::wait_until("the first TLS uplink to go", gone).await;

    let again = UplinkSat::connect(&rig, Some(id.pin()), "kobe", Egress::Personal, &new).await;
    assert_eq!(
        plain_token_outcome(rig.ws_port, &token).await,
        Err("unknown".to_string())
    );
    again.close().await;
}

// ── 8e. token_secured: what "Secure" means ────────────────────────────────────

fn secured_in_registry(rig: &Rig, id: &str) -> bool {
    let (devices, hosts) = rig.registry.summaries(|_| false);
    devices
        .iter()
        .chain(hosts.iter())
        .find(|d| d.id == id)
        .unwrap_or_else(|| panic!("{id} listed"))
        .token_secured
}

#[tokio::test]
async fn a_device_paired_over_tls_is_token_secured_and_one_paired_in_the_clear_is_not() {
    let rig = Rig::new().await;
    let id = secure(&rig);
    let mut admin = rig.unix(vec![], false).await;

    let over_tls = pair_start_keyed(&mut admin, None).await;
    let (tls_id, _) = paired_ids(tls_redeem(&rig, id.pin(), &over_tls.code, "Over TLS").await);
    let in_the_clear = pair_start_keyed(&mut admin, None).await;
    let (plain_id, _) = paired_ids(
        rig.redeem(
            &in_the_clear.code,
            "In the clear",
            DeviceKind::Iphone,
            false,
        )
        .await
        .0,
    );

    assert!(secured_in_registry(&rig, &tls_id));
    assert!(!secured_in_registry(&rig, &plain_id));
    assert_eq!(record(&rig, &tls_id)["token_secured"], json!(true));
    assert!(record(&rig, &plain_id).get("token_secured").is_none());
    let (devices, _) = admin.device_list().await;
    assert!(named(&devices, "Over TLS").token_secured);
    assert!(!named(&devices, "In the clear").token_secured);
}

#[tokio::test]
async fn a_watch_paired_over_tls_is_token_secured_and_one_paired_in_the_clear_is_not() {
    let rig = Rig::new().await;
    let id = secure(&rig);
    let mut admin = rig.unix(vec![], false).await;
    let over_tls = admin.pair_start(None).await;
    let resp = tls_exchange(
        rig.ws_port,
        id.pin(),
        &post(PAIR, None, &watch_pair_body(&over_tls.code)),
    )
    .await;
    assert_eq!(resp.status, 200, "{}", resp.text());
    let tls_watch = resp.json()["device_id"].as_str().unwrap().to_string();

    let in_the_clear = admin.pair_start(None).await;
    let resp = http_pair(rig.ws_port, &in_the_clear.code, "Watch").await;
    assert_eq!(resp.status, 200, "{}", resp.text());
    let plain_watch = resp.json()["device_id"].as_str().unwrap().to_string();

    assert!(secured_in_registry(&rig, &tls_watch));
    assert!(!secured_in_registry(&rig, &plain_watch));
}

#[tokio::test]
async fn a_rotation_secures_the_token_and_the_secured_token_seen_in_the_clear_loses_it_with_a_warning(
) {
    let rig = Rig::new().await;
    let id = secure(&rig);
    let phone = rig.mint_device("iPhone");
    let mut admin = rig.unix(vec![Topic::Devices], false).await;
    assert!(!secured_in_registry(&rig, &phone.device_id));
    let mut conn = tls_device(&rig, id.pin(), &phone.token, vec![]).await;
    let new = secure_with_a_local_code(&mut admin, &mut conn).await;
    assert!(
        !secured_in_registry(&rig, &phone.device_id),
        "a pending token is not yet the token"
    );
    tls_token_outcome(rig.ws_port, id.pin(), &new)
        .await
        .expect("promoted over TLS");
    assert!(secured_in_registry(&rig, &phone.device_id));
    assert_eq!(record(&rig, &phone.device_id)["token_secured"], json!(true));
    // The promotion is broadcast (frames from before it may still be in flight).
    admin
        .next_matching("a devices frame that says it is secure", |m| {
            matches!(m, ServerMsg::Devices { devices, .. }
                if devices.iter().any(|d| d.name == "iPhone" && d.token_secured))
        })
        .await;
    let mut lister = rig.unix(vec![], false).await;
    let (devices, _) = lister.device_list().await;
    assert!(named(&devices, "iPhone").token_secured);

    // In the clear it is still served (require_tls is off), and no longer secure.
    plain_token_outcome(rig.ws_port, &new)
        .await
        .expect("served in the clear");
    admin
        .next_matching("a devices frame that says it is not secure", |m| {
            matches!(m, ServerMsg::Devices { devices, .. }
                if devices.iter().any(|d| d.name == "iPhone" && !d.token_secured))
        })
        .await;
    assert!(!secured_in_registry(&rig, &phone.device_id));
    assert!(record(&rig, &phone.device_id)
        .get("token_secured")
        .is_none());
    assert!(
        warned_about(&phone.device_id),
        "no warning that a secured token was used in the clear"
    );
    assert!(!captured_logs().contains(&new), "the token was logged");
}

// ── 9. last_transport ─────────────────────────────────────────────────────────

#[tokio::test]
async fn a_tls_connection_is_recorded_as_tls_in_the_list_and_in_devices_json() {
    let rig = Rig::new().await;
    let id = secure(&rig);
    let phone = rig.mint_device("iPhone");
    let mut admin = rig.unix(vec![], false).await;
    let (devices, _) = admin.device_list().await;
    assert_eq!(named(&devices, "iPhone").last_transport, None);
    assert!(record(&rig, &phone.device_id)
        .get("last_transport")
        .is_none());

    let _conn = tls_device(&rig, id.pin(), &phone.token, vec![]).await;
    let (devices, _) = admin.device_list().await;
    assert_eq!(
        named(&devices, "iPhone").last_transport,
        Some(LastTransport::Tls)
    );
    let raw = admin
        .raw
        .iter()
        .rev()
        .find(|r| r.contains("\"devices\""))
        .unwrap();
    assert!(raw.contains(r#""last_transport":"tls""#), "{raw}");
    Rig::wait_until("devices.json to say tls", || {
        record(&rig, &phone.device_id)["last_transport"] == "tls"
    })
    .await;
}

#[tokio::test]
async fn a_plaintext_connection_is_recorded_as_plain_and_a_later_tls_one_replaces_it() {
    let rig = Rig::new().await;
    let id = secure(&rig);
    let phone = rig.mint_device("iPhone");
    let mut admin = rig.unix(vec![], false).await;
    let plain = rig.device(&phone.token, &[], vec![]).await;
    let (devices, _) = admin.device_list().await;
    assert_eq!(
        named(&devices, "iPhone").last_transport,
        Some(LastTransport::Plain)
    );
    Rig::wait_until("devices.json to say plain", || {
        record(&rig, &phone.device_id)["last_transport"] == "plain"
    })
    .await;
    drop(plain);

    let _secure = tls_device(&rig, id.pin(), &phone.token, vec![]).await;
    let (devices, _) = admin.device_list().await;
    assert_eq!(
        named(&devices, "iPhone").last_transport,
        Some(LastTransport::Tls)
    );
}

#[tokio::test]
async fn a_watch_and_a_satellite_are_recorded_by_how_they_came_in() {
    let rig = Rig::new().await;
    let id = secure(&rig);
    let tls_watch = mint_watch(&rig, "Watch");
    let plain_watch = mint_watch(&rig, "Watch");
    let snap = tls_exchange(
        rig.ws_port,
        id.pin(),
        &post(SNAPSHOT, Some(&tls_watch.token), "{}"),
    )
    .await;
    assert_eq!(snap.status, 200);
    assert_eq!(
        http_snapshot(rig.ws_port, &plain_watch.token).await.status,
        200
    );
    let (sat_id, token) = enrol_satellite(&rig, "kobe", Egress::Work);
    let _sat = UplinkSat::connect(&rig, Some(id.pin()), "kobe", Egress::Work, &token).await;

    let (devices, hosts) = rig.registry.summaries(|_| false);
    let of = |list: &[DeviceSummary], id: &str| {
        list.iter()
            .find(|d| d.id == id)
            .unwrap_or_else(|| panic!("{id} listed"))
            .last_transport
    };
    assert_eq!(of(&devices, &tls_watch.device_id), Some(LastTransport::Tls));
    assert_eq!(
        of(&devices, &plain_watch.device_id),
        Some(LastTransport::Plain)
    );
    assert_eq!(of(&hosts, &sat_id), Some(LastTransport::Tls));
}

/// A row of the `devices` frame. `seen`: it has connected before.
fn summary(name: &str, seen: bool, secured: bool, old_token_seen: Option<&str>) -> DeviceSummary {
    let mut v = json!({
        "id": format!("dev_{name}"),
        "name": name,
        "kind": "iphone",
        "paired_at": "2026-11-20T10:00:00Z",
        "tier": "watch",
    });
    if seen {
        v["last_seen_at"] = json!("2026-11-25T09:30:00Z");
        // The transport of the last connection is diagnostic: it says nothing
        // about whether the token is secure.
        v["last_transport"] = json!("tls");
    }
    if secured {
        v["token_secured"] = json!(true);
    }
    if let Some(at) = old_token_seen {
        v["old_token_seen_at"] = json!(at);
    }
    serde_json::from_value(v).unwrap()
}

#[test]
fn device_list_prints_a_security_column_secure_not_secure_or_a_dash() {
    let devices = vec![
        summary("Tokyo", true, true, None),
        summary("Kitchen", true, false, None),
        summary("Drawer", false, false, None),
    ];
    let now: chrono::DateTime<Utc> = "2026-11-25T10:00:00Z".parse().unwrap();
    let out = format_device_list(&devices, &[], false, now);
    let line = |name: &str| {
        out.lines()
            .find(|l| l.starts_with(name))
            .unwrap_or_else(|| panic!("no line for {name} in:\n{out}"))
            .trim_end()
            .to_string()
    };
    let header = out.lines().next().unwrap().trim_end();
    assert!(header.starts_with("NAME"), "{out}");
    assert!(
        header.to_uppercase().ends_with("SECURITY"),
        "the last column is Security: {out}"
    );
    assert!(!header.to_uppercase().contains("CONNECTION"), "{out}");
    assert!(
        line("Tokyo").ends_with("Secure") && !line("Tokyo").ends_with("Not secure"),
        "{out}"
    );
    assert!(line("Kitchen").ends_with("Not secure"), "{out}");
    assert!(line("Drawer").ends_with('—'), "{out}");
}

#[test]
fn a_device_connected_over_tls_with_a_token_minted_in_the_clear_is_not_called_secure() {
    // `last_transport` is "tls" on this row (summary() sets it), but its token
    // was never secured: "Secure" is `token_secured`.
    let devices = vec![summary("Phone", true, false, None)];
    let now: chrono::DateTime<Utc> = "2026-11-25T10:00:00Z".parse().unwrap();
    let out = format_device_list(&devices, &[], false, now);
    let row = out
        .lines()
        .find(|l| l.starts_with("Phone"))
        .unwrap()
        .trim_end();
    assert!(row.ends_with("Not secure"), "{out}");
}

#[test]
fn device_list_flags_an_old_token_that_turned_up_after_the_device_was_secured() {
    let devices = vec![
        summary("Ada's iPhone", true, true, Some("2026-11-26T08:00:00Z")),
        summary("Bo's iPhone", true, true, None),
    ];
    let now: chrono::DateTime<Utc> = "2026-11-26T10:00:00Z".parse().unwrap();
    let out = format_device_list(&devices, &[], false, now);
    let flags: Vec<&str> = out.lines().filter(|l| l.starts_with("! ")).collect();
    assert_eq!(flags.len(), 1, "one flag, for the one row: {out}");
    let flag = flags[0];
    assert!(
        flag.starts_with("! Ada's iPhone: an old token was used "),
        "{flag}"
    );
    assert!(
        flag.ends_with(
            ", after it was secured. If Ada's iPhone still works, nothing to do; \
             if it stopped working, remove it and pair it again."
        ),
        "{flag}"
    );
    let when = flag
        .strip_prefix("! Ada's iPhone: an old token was used ")
        .and_then(|r| {
            r.strip_suffix(
                ", after it was secured. If Ada's iPhone still works, nothing to do; \
                 if it stopped working, remove it and pair it again.",
            )
        })
        .unwrap();
    assert!(!when.trim().is_empty(), "the line says when: {flag}");
    assert!(!out.contains("Bo's iPhone: an old token"), "{out}");
    assert!(
        !flag.contains("replaced before"),
        "a secured device is not told its token was replaced before it was secured: {flag}"
    );
}

#[test]
fn device_list_words_an_old_token_on_a_device_that_was_never_secured_as_replaced_before_it_was_secured(
) {
    let devices = vec![summary(
        "Cy's iPad",
        true,
        false,
        Some("2026-11-26T08:00:00Z"),
    )];
    let now: chrono::DateTime<Utc> = "2026-11-26T10:00:00Z".parse().unwrap();
    let out = format_device_list(&devices, &[], false, now);
    let flags: Vec<&str> = out.lines().filter(|l| l.starts_with("! ")).collect();
    assert_eq!(flags.len(), 1, "{out}");
    let flag = flags[0];
    let tail = ". It was replaced before Cy's iPad was secured. If Cy's iPad still works, \
                nothing to do; if it stopped working, remove it and pair it again.";
    let when = flag
        .strip_prefix("! Cy's iPad: an old token was used ")
        .and_then(|r| r.strip_suffix(tail))
        .unwrap_or_else(|| panic!("unexpected wording: {flag}"));
    assert!(!when.trim().is_empty(), "the line says when: {flag}");
    assert!(
        !flag.contains("after it was secured"),
        "an unsecured device's token was not replaced after it was secured: {flag}"
    );
}

// ── 11. with no identity, nothing claims TLS ──────────────────────────────────

#[tokio::test]
async fn without_an_identity_there_is_no_fp_no_fingerprint_no_tls_v1_and_no_pin() {
    let rig = Rig::new().await;
    let mut admin = rig.unix(vec![], false).await;
    assert!(!has_tls_feature(&admin.features()));
    let pairing = pair_start_keyed(&mut admin, None).await;
    assert_eq!(
        link_param(&pairing.server_url, "fp"),
        None,
        "{}",
        pairing.server_url
    );
    assert_eq!(pairing.server_fingerprint, None);
    assert!(
        pairing.raw.get("server_fingerprint").is_none(),
        "{}",
        pairing.raw
    );

    let phone = rig.mint_device("iPhone");
    let plain = rig.device(&phone.token, &[], vec![]).await;
    assert!(!has_tls_feature(&plain.features()));
    let mut sock = rig.pairing_socket().await;
    assert!(!has_tls_feature(&pairing_hello(&mut sock).await));
    let mut tcp = rig.tcp_raw().await;
    tcp.handshake(&[], vec![], false).await;
    assert!(!has_tls_feature(&tcp.features()));

    let resp = http_pair(rig.ws_port, &pairing.code, "Watch").await;
    assert_eq!(resp.status, 200, "{}", resp.text());
    assert!(resp.json().get("pin").is_none(), "{}", resp.text());

    let act = act_phone(&rig, "Act iPhone");
    let mut conn = rig.device(&act.minted.token, &[], vec![]).await;
    let (msg, action_id) = act.request();
    conn.send(&msg).await;
    let want = action_id.clone();
    conn.next_matching("the watch code", move |m| {
        matches!(m, ServerMsg::DeviceWatchPairing { request_id, .. } if *request_id == want)
    })
    .await;
    let raw = conn
        .raw
        .iter()
        .find(|r| r.contains("device_watch_pairing"))
        .unwrap();
    assert!(!raw.contains("\"pin\""), "{raw}");
}

#[tokio::test]
async fn with_the_identity_loaded_every_transport_says_tls_v1_and_no_welcome_carries_the_key() {
    let rig = Rig::new().await;
    let id = secure(&rig);
    let phone = rig.mint_device("iPhone");
    let unix = rig.unix(vec![], false).await;
    let mut tcp = rig.tcp_raw().await;
    tcp.handshake(&[], vec![], false).await;
    let plain = rig.device(&phone.token, &[], vec![]).await;
    let secure_conn = tls_device(&rig, id.pin(), &phone.token, vec![]).await;
    for (what, conn) in [
        ("unix", &unix),
        ("tcp", &tcp),
        ("plaintext WebSocket", &plain),
        ("TLS WebSocket", &secure_conn),
    ] {
        assert!(
            has_tls_feature(&conn.features()),
            "{what}: {:?}",
            conn.features()
        );
    }
    let mut plain_pairing = rig.pairing_socket().await;
    assert!(has_tls_feature(&pairing_hello(&mut plain_pairing).await));
    let mut tls_pairing = tls_ws(rig.ws_port, id.pin(), None).await;
    assert!(has_tls_feature(&pairing_hello(&mut tls_pairing).await));

    let fp = fp_of(&id);
    for conn in [
        &unix,
        &tcp,
        &plain,
        &secure_conn,
        &plain_pairing,
        &tls_pairing,
    ] {
        for raw in conn.raw.iter().filter(|r| r.contains("\"welcome\"")) {
            assert!(
                !raw.contains(&fp) && !raw.contains(id.fingerprint()),
                "a Welcome carried the key: {raw}"
            );
        }
    }
}

// ── 12. privacy ───────────────────────────────────────────────────────────────

/// What a TLS 1.2-only client sends in the clear on its way to being refused:
/// the server name it asks for. Distinctive, so a log line holding it is found.
const SNI_CANARY: &str = "sni-canary-7f3a.example";

#[tokio::test]
async fn no_key_token_code_or_frame_text_reaches_any_log_line() {
    let rig = Rig::new().await;
    let id = secure(&rig);
    let key_pem = std::fs::read_to_string(tls_dir(&rig).join(tls::KEY_FILE)).unwrap();

    // Pairing a phone over TLS.
    let mut admin = rig.unix(vec![], false).await;
    let pairing = pair_start_keyed(&mut admin, None).await;
    let token = paired_token(tls_redeem(&rig, id.pin(), &pairing.code, "Ada's iPhone").await);

    // A refused and a granted rotation, and the first use of the new token.
    let mut codes = vec![pairing.code.clone()];
    let mut plain = rig.device(&token, &[], vec![]).await;
    let for_plaintext = pair_start_keyed(&mut admin, None).await;
    codes.push(for_plaintext.code.clone());
    assert_eq!(
        admin_error_reason(rotate_on(&mut plain, &for_plaintext.code, None).await),
        "tls_required"
    );
    let mut conn = tls_device(&rig, id.pin(), &token, vec![]).await;
    let guess = wrong_code(&for_plaintext.code);
    codes.push(guess.clone());
    assert_eq!(
        admin_error_reason(rotate_on(&mut conn, &guess, None).await),
        "code_invalid"
    );
    let granted = pair_start_keyed(&mut admin, None).await;
    codes.push(granted.code.clone());
    let rotated = new_token(rotate_on(&mut conn, &granted.code, None).await);
    // The first use of the rotated token (a full handshake: Hello, Subscribe).
    let mut conn = tls_device(&rig, id.pin(), &rotated, vec![]).await;
    // The old token turning up again, over TLS and in the clear.
    for pin in [Some(id.pin()), None] {
        let (_, closed) = denial(rig.ws_port, pin, &token).await;
        assert_eq!(closed, Some(CLOSE_UNAUTHORIZED));
    }

    // An Act device: a proof refused, then a proof granted.
    let act = act_phone(&rig, "Act iPhone");
    let mut act_conn = tls_device(&rig, id.pin(), &act.minted.token, vec![]).await;
    let for_act = pair_start_keyed(&mut admin, None).await;
    codes.push(for_act.code.clone());
    let stranger = DeviceKey::new();
    let bad_rid = request_id();
    let bad_proof = stranger.sign(&rotate_message(&act.minted.device_id, &bad_rid, id.pin()));
    assert_eq!(
        admin_error_reason(
            rotate_with_id(
                &mut act_conn,
                &bad_rid,
                &for_act.code,
                Some(bad_proof.as_str())
            )
            .await
        ),
        "bad_proof"
    );
    let good_rid = request_id();
    let good_proof = act
        .key
        .sign(&rotate_message(&act.minted.device_id, &good_rid, id.pin()));
    let act_rotated = new_token(
        rotate_with_id(
            &mut act_conn,
            &good_rid,
            &for_act.code,
            Some(good_proof.as_str()),
        )
        .await,
    );

    // A frame with text, and one that does not decode.
    conn.send_text(
        json!({"type": "session_send", "tag": "nobody-1", "text": "FRAME-MARKER-q7Zx"}).to_string(),
    )
    .await;
    conn.send_text(r#"{"type":"no_such_verb","text":"DECODE-MARKER-k2Vw"}"#.to_string())
        .await;
    conn.send_text(r#"{"type":"session_send","tag":7,"text":"DECODE-MARKER-k2Vw"}"#.to_string())
        .await;
    conn.sync().await;

    // A watch, paired and read over TLS.
    let watch_pairing = admin.pair_start(None).await;
    codes.push(watch_pairing.code.clone());
    let resp = tls_exchange(
        rig.ws_port,
        id.pin(),
        &post(PAIR, None, &watch_pair_body(&watch_pairing.code)),
    )
    .await;
    let watch_token = resp.json()["token"].as_str().unwrap().to_string();
    let snap = tls_exchange(
        rig.ws_port,
        id.pin(),
        &post(SNAPSHOT, Some(&watch_token), "{}"),
    )
    .await;
    assert_eq!(snap.status, 200);

    // Ten clients that cannot speak TLS 1.3 and say who they want to talk to.
    let only_12 = client_config_for(id.pin(), &[&rustls::version::TLS12]);
    for _ in 0..10 {
        let failed = tls_stream_with(rig.ws_port, only_12.clone(), SNI_CANARY).await;
        assert!(failed.is_err(), "a TLS 1.2 handshake was completed");
    }

    let logs = captured_logs();
    assert!(
        logs.contains(&format!(
            "TLS identity created; fingerprint {}",
            id.fingerprint()
        )),
        "the identity's creation is logged with its fingerprint"
    );
    assert_no_key_material(&logs, &key_pem, "the log");
    for (what, secret) in [
        ("the phone's token", &token),
        ("the rotated token", &rotated),
        ("the Act device's rotated token", &act_rotated),
        ("the watch's token", &watch_token),
        ("a good proof", &good_proof),
        ("a refused proof", &bad_proof),
    ] {
        assert!(!logs.contains(secret.as_str()), "{what} was logged");
    }
    for hashed in [&token, &rotated, &act_rotated] {
        assert!(
            !logs.contains(&token_hash(hashed)),
            "a token hash was logged"
        );
    }
    for code in &codes {
        assert!(
            !contains_digit_run(&logs, code),
            "a pairing code was logged"
        );
    }
    assert!(!logs.contains("FRAME-MARKER"), "frame text was logged");
    assert!(
        !logs.contains("DECODE-MARKER"),
        "decode-error text was logged"
    );
    // The `log` crate is bridged and TRACE is on, and still: rustls says nothing
    // about clients that fail the handshake, and a server name is no one's to log.
    let rustls_lines: Vec<&str> = logs.lines().filter(|l| l.contains("rustls")).collect();
    assert!(rustls_lines.is_empty(), "rustls lines: {rustls_lines:?}");
    assert!(
        !logs.contains("sni-canary"),
        "a client's server name was logged"
    );
}

// ── S2. a handshake counts against the address ────────────────────────────────

/// Complete a TLS handshake and close without sending a request.
async fn bare_handshake(port: u16, pin: &str) {
    drop(tls_stream(port, pin).await);
}

#[tokio::test]
async fn thirty_bare_tls_handshakes_from_one_address_use_up_its_unauthenticated_allowance() {
    let rig = Rig::new().await;
    let id = secure(&rig);
    for _ in 0..30 {
        bare_handshake(rig.ws_port, id.pin()).await;
    }
    // An unauthenticated TLS upgrade from that address is refused: either the
    // connection is closed before the handshake, or it is told 429.
    let refused = try_tls_ws(rig.ws_port, id.pin(), None, "/", &[])
        .await
        .err()
        .expect("an unauthenticated upgrade from a hammering address was served");
    assert!(
        matches!(refused, TlsFail::Tls(_)) || refused.status() == Some(429),
        "{refused:?}"
    );
}

#[tokio::test]
async fn a_paired_tls_upgrade_is_served_after_one_bare_handshake_from_its_address() {
    let rig = Rig::new().await;
    let id = secure(&rig);
    let phone = rig.mint_device("iPhone");
    bare_handshake(rig.ws_port, id.pin()).await;
    tls_token_outcome(rig.ws_port, id.pin(), &phone.token)
        .await
        .expect("a paired device is served");
    // And an unauthenticated one too: one handshake is nowhere near the limit.
    let mut sock = tls_ws(rig.ws_port, id.pin(), None).await;
    assert!(has_tls_feature(&pairing_hello(&mut sock).await));
}

#[tokio::test]
async fn a_second_address_is_not_held_to_the_first_ones_bare_handshakes() {
    let rig = Rig::new().await;
    let id = secure(&rig);
    let other: std::net::IpAddr = "127.0.0.2".parse().unwrap();
    // macOS answers only for 127.0.0.1: nothing to test there (Linux, where the
    // sandbox and CI run, answers for the whole of 127/8).
    let Some(probe) = tls_stream_from(rig.ws_port, id.pin(), other).await else {
        eprintln!("skipped: this host cannot bind the source address 127.0.0.2");
        return;
    };
    drop(probe.expect("a handshake from 127.0.0.2"));
    for _ in 0..30 {
        bare_handshake(rig.ws_port, id.pin()).await;
    }
    let refused = try_tls_ws(rig.ws_port, id.pin(), None, "/", &[])
        .await
        .err()
        .expect("127.0.0.1 is over its limit");
    assert!(
        matches!(refused, TlsFail::Tls(_)) || refused.status() == Some(429),
        "{refused:?}"
    );

    // 127.0.0.2 is unaffected: its upgrade is answered 101.
    let mut stream = tls_stream_from(rig.ws_port, id.pin(), other)
        .await
        .expect("bindable")
        .expect("a handshake from 127.0.0.2 after 127.0.0.1 was limited");
    stream.write_all(&upgrade_request(None)).await.unwrap();
    let mut head = [0u8; 12];
    tokio::time::timeout(READ_TIMEOUT, stream.read_exact(&mut head))
        .await
        .expect("an answer")
        .expect("the status line");
    assert_eq!(
        &head[..],
        b"HTTP/1.1 101",
        "{}",
        String::from_utf8_lossy(&head)
    );
}

// ── S5. how loopback is decided ───────────────────────────────────────────────

fn ip(s: &str) -> std::net::IpAddr {
    s.parse().unwrap()
}

/// A hub with `require_tls` on, and the verdicts for `addresses`.
async fn refused_by_a_requiring_hub(addresses: &[&str]) -> Vec<(String, bool)> {
    let rig = Rig::new().await;
    rig.hub.set_require_tls(true);
    addresses
        .iter()
        .map(|a| (a.to_string(), rig.hub.refuses_plaintext_from(ip(a))))
        .collect()
}

#[tokio::test]
async fn with_require_tls_loopback_in_every_spelling_is_exempt() {
    for (address, refused) in
        refused_by_a_requiring_hub(&["127.0.0.1", "127.4.5.6", "::1", "::ffff:127.0.0.1"]).await
    {
        assert!(!refused, "{address} is loopback and must be served");
    }
}

#[tokio::test]
async fn with_require_tls_private_and_shared_ipv4_ranges_are_the_network() {
    for (address, refused) in refused_by_a_requiring_hub(&[
        "10.0.0.1",
        "192.168.1.10",
        "172.16.0.1",
        "100.64.0.1",
        "0.0.0.0",
    ])
    .await
    {
        assert!(refused, "{address} is not loopback and must be refused");
    }
}

#[tokio::test]
async fn with_require_tls_ipv6_link_local_unique_local_documentation_and_unspecified_are_the_network(
) {
    for (address, refused) in
        refused_by_a_requiring_hub(&["fe80::1", "fd00::1", "2001:db8::1", "::"]).await
    {
        assert!(refused, "{address} is not loopback and must be refused");
    }
}

#[tokio::test]
async fn with_require_tls_a_v4_mapped_address_is_judged_by_the_address_inside_it() {
    for (address, refused) in
        refused_by_a_requiring_hub(&["::ffff:10.0.0.1", "::ffff:192.168.1.10"]).await
    {
        assert!(
            refused,
            "{address} maps a network address and must be refused"
        );
    }
    assert!(
        !refused_by_a_requiring_hub(&["::ffff:127.0.0.1"]).await[0].1,
        "a mapped loopback is loopback"
    );
}

#[tokio::test]
async fn with_require_tls_off_nothing_is_refused() {
    let rig = Rig::new().await;
    for a in [
        "10.0.0.1",
        "192.168.1.10",
        "fe80::1",
        "::ffff:10.0.0.1",
        "0.0.0.0",
        "::",
    ] {
        assert!(!rig.hub.refuses_plaintext_from(ip(a)), "{a}");
    }
    rig.hub.set_require_tls(true);
    assert!(rig.hub.refuses_plaintext_from(ip("10.0.0.1")));
    rig.hub.set_require_tls(false);
    assert!(!rig.hub.refuses_plaintext_from(ip("10.0.0.1")));
}

#[tokio::test]
async fn treating_loopback_as_network_removes_the_exemption() {
    let rig = Rig::new().await;
    rig.hub.set_require_tls(true);
    rig.hub.treat_loopback_as_network();
    for a in ["127.0.0.1", "127.4.5.6", "::1", "::ffff:127.0.0.1"] {
        assert!(rig.hub.refuses_plaintext_from(ip(a)), "{a}");
    }
}
