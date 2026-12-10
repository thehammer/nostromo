//! TLS on the device listener's own port, from outside: real rustls handshakes
//! in-process against the real listener (`tests/support/ws_rig.rs`), with a
//! client that pins the daemon's key the way THE WIRE says a device must
//! (`tests/support/tls_rig.rs`, written from the formula, not from the
//! daemon's code).
//!
//! What these pin (the numbers are the plan's cases):
//! 1. one port serves both: a first byte `0x16` is TLS, anything else is
//!    plaintext exactly as before, and one device may use both at once;
//! 2. pairing over TLS, and the pairing link carries `fp=` and the fingerprint;
//! 3. the watch's HTTP path over TLS, with `Origin` still refused;
//! 4. a satellite's uplink over TLS;
//! 5. a wrong pin never gets a request through;
//! 6. a stalled or garbled handshake is cut at the handshake deadline and holds
//!    its unauthenticated slot meanwhile;
//! 7. `require_tls`: exactly the 426 bytes for network plaintext, loopback
//!    exempt, fail closed with no identity;
//! 8. two-phase token rotation, over TLS only, for the device itself;
//! 9. `last_transport` per device, listed and persisted;
//! 11. with no identity nothing claims TLS;
//! 12. no key, token, code or frame text in any log line.
//!
//! The identity itself (files, modes, reissue, rotate, the CLI) is
//! `tests/tls_identity.rs`; the wire shapes are `tests/tls_wire_golden.rs`.

use std::time::{Duration, Instant};

use chrono::Utc;
use nostromo::device_cli::{connection_cell, format_device_list, pairing_key_lines};
use nostromo::ipc::devices::{DeviceKind, DeviceStanding, DeviceSummary, Egress, LastTransport};
use nostromo::ipc::protocol::{ClientMsg, ServerMsg, Topic, FEATURE_TLS};
use nostromo::ipc::tls::{self, Identity};
use nostromo::ipc::ws::WsLimits;
use rustls::pki_types::ServerName;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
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
async fn the_listener_offers_alpn_http_1_1_and_serves_a_tls_1_2_only_client() {
    let rig = Rig::new().await;
    let id = secure(&rig);
    let watch = mint_watch(&rig, "Watch");
    let s = tls_stream(rig.ws_port, id.pin()).await.expect("TLS");
    assert_eq!(s.get_ref().1.alpn_protocol(), Some(&b"http/1.1"[..]));
    drop(s);

    let only_12 = client_config_for(id.pin(), &[&rustls::version::TLS12]);
    let mut s12 = tls_stream_with(rig.ws_port, only_12, "127.0.0.1")
        .await
        .expect("TLS 1.2 is served");
    assert_eq!(
        s12.get_ref().1.protocol_version(),
        Some(rustls::ProtocolVersion::TLSv1_2)
    );
    // And it carries a whole request.
    s12.write_all(&post(SNAPSHOT, Some(&watch.token), "{}"))
        .await
        .unwrap();
    let (raw, closed) = read_to_close(&mut s12, READ_TIMEOUT).await;
    assert!(closed);
    assert_eq!(parse_response(raw).status, 200);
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
fn device_pair_prints_the_server_key_and_for_a_satellite_the_command_to_run_there() {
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
                "On kobe, run: nostromo uplink pair --url wss://100.64.0.7:47101 --pin sha256/{fp} 123456"
            ),
        ]
    );
    let bare = "nostromo://pair?v=1&host=100.64.0.7&port=47101&code=123456";
    assert!(pairing_key_lines(bare, None, None).is_empty());
    assert!(pairing_key_lines(bare, None, Some("kobe")).is_empty());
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
    let over = try_tls_ws(rig.ws_port, id.pin(), None, "/", &[])
        .await
        .err()
        .expect("over the upgrade limit");
    assert_eq!(over.status(), Some(429), "{over:?}");
    // ...and a paired device is not limited.
    tls_token_outcome(rig.ws_port, id.pin(), &phone.token)
        .await
        .expect("a paired phone is served");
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

#[tokio::test]
async fn a_rotate_over_plaintext_is_refused_tls_required_and_nothing_is_issued() {
    let rig = Rig::new().await;
    let _id = secure(&rig);
    let phone = rig.mint_device("iPhone");
    let mut plain = rig.device(&phone.token, &[], vec![]).await;
    assert_eq!(
        admin_error_reason(rotate_on(&mut plain).await),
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
}

#[tokio::test]
async fn a_rotate_over_tls_answers_that_connection_alone_and_the_old_token_works_until_the_new_one_is_used(
) {
    let rig = Rig::new().await;
    let id = secure(&rig);
    let phone = rig.mint_device("iPhone");
    let old = phone.token.clone();
    let mut conn = tls_device(&rig, id.pin(), &old, vec![]).await;
    let mut sibling = tls_device(&rig, id.pin(), &old, vec![]).await;

    let new = new_token(rotate_on(&mut conn).await);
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
    // The first use of the new one makes it the token...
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
    // Control: 23 hours is within the day.
    tls_token_outcome(rig.ws_port, id.pin(), &fresh_new)
        .await
        .expect("a rotation 23 hours old is still good");
}

#[tokio::test]
async fn a_second_rotate_replaces_the_first_pending_token() {
    let rig = Rig::new().await;
    let id = secure(&rig);
    let phone = rig.mint_device("iPhone");
    let mut conn = tls_device(&rig, id.pin(), &phone.token, vec![]).await;
    let first = new_token(rotate_on(&mut conn).await);
    let second = new_token(rotate_on(&mut conn).await);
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
async fn a_revoke_ends_the_old_and_the_pending_token_together() {
    let rig = Rig::new().await;
    let id = secure(&rig);
    let phone = rig.mint_device("iPhone");
    let mut conn = tls_device(&rig, id.pin(), &phone.token, vec![]).await;
    let pending = new_token(rotate_on(&mut conn).await);
    let mut admin = rig.unix(vec![], false).await;
    assert!(matches!(
        admin.revoke(&phone.device_id).await,
        ServerMsg::DeviceRevoked { .. }
    ));

    assert_eq!(
        plain_token_outcome(rig.ws_port, &phone.token).await,
        Err("revoked".to_string())
    );
    assert!(
        tls_token_outcome(rig.ws_port, id.pin(), &pending)
            .await
            .is_err(),
        "a pending token outlived the revoke"
    );
    assert!(record(&rig, &phone.device_id)
        .get("pending_token_hash")
        .is_none());
}

#[tokio::test]
async fn a_phone_rotates_only_its_own_token() {
    let rig = Rig::new().await;
    let id = secure(&rig);
    let mine = rig.mint_device("Ada's iPhone");
    let theirs = rig.mint_device("Bo's iPhone");
    let mut conn = tls_device(&rig, id.pin(), &mine.token, vec![]).await;
    let new = new_token(rotate_on(&mut conn).await);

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
    let rig_ref = &rig;
    let gone = move || !rig_ref.hub.router().is_connected("kobe");

    let mut plain = UplinkSat::connect(&rig, None, "kobe", Egress::Personal, &token).await;
    let refused = plain.rotate().await;
    assert_eq!(refused["type"], "device_admin_error", "{refused}");
    assert_eq!(refused["reason"], "tls_required", "{refused}");
    plain.close().await;
    Rig::wait_until("the plaintext uplink to go", gone).await;

    let mut sat = UplinkSat::connect(&rig, Some(id.pin()), "kobe", Egress::Personal, &token).await;
    let answer = sat.rotate().await;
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

fn summary(name: &str, transport: Option<&str>) -> DeviceSummary {
    let mut v = json!({
        "id": format!("dev_{name}"),
        "name": name,
        "kind": "iphone",
        "paired_at": "2026-11-20T10:00:00Z",
        "tier": "watch",
    });
    if let Some(t) = transport {
        v["last_transport"] = json!(t);
    }
    serde_json::from_value(v).unwrap()
}

#[test]
fn device_list_prints_a_connection_column_secure_not_secure_or_a_dash() {
    assert_eq!(connection_cell(Some(LastTransport::Tls)), "Secure");
    assert_eq!(connection_cell(Some(LastTransport::Plain)), "Not secure");
    assert_eq!(connection_cell(None), "—");
    assert_ne!(
        connection_cell(Some(LastTransport::Unknown)),
        "Secure",
        "a transport this build does not know is never called secure"
    );

    let devices = vec![
        summary("Tokyo", Some("tls")),
        summary("Kitchen", Some("plain")),
        summary("Drawer", None),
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
    assert!(header.ends_with("CONNECTION"), "the last column: {out}");
    assert!(
        line("Tokyo").ends_with("Secure") && !line("Tokyo").ends_with("Not secure"),
        "{out}"
    );
    assert!(line("Kitchen").ends_with("Not secure"), "{out}");
    assert!(line("Drawer").ends_with('—'), "{out}");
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
    let mut plain = rig.device(&token, &[], vec![]).await;
    assert_eq!(
        admin_error_reason(rotate_on(&mut plain).await),
        "tls_required"
    );
    let mut conn = tls_device(&rig, id.pin(), &token, vec![]).await;
    let rotated = new_token(rotate_on(&mut conn).await);
    // The first use of the rotated token (a full handshake: Hello, Subscribe).
    let mut conn = tls_device(&rig, id.pin(), &rotated, vec![]).await;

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
        ("the watch's token", &watch_token),
    ] {
        assert!(!logs.contains(secret.as_str()), "{what} was logged");
    }
    for code in [&pairing.code, &watch_pairing.code] {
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
}
