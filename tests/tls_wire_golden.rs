//! The TLS wire, as golden files: `tests/fixtures/tls/`.
//!
//! * `pin-vector.json`: a fixed P-256 point, its SPKI DER, its pin and its
//!   fingerprint, computed outside Rust (Python's hashlib and base64) and
//!   checked here against `tls::spki_for_point`, `pin_of_spki` and
//!   `fingerprint_of_spki`. Kit and the Mac read the same file.
//! * `pair-link-with-fp.json`: a pairing link with `fp=`, and its parts; the
//!   daemon's own link is checked to have exactly that shape.
//! * the frames (`server-*`, `client-*`): the exact bytes serde produces
//!   (pretty JSON and a trailing newline, as `tests/act_wire_golden.rs`), and
//!   each decodes back to the same bytes. Where the daemon has a code path
//!   that makes the frame (a pairing start, a rotation), the frame is taken
//!   from a real `DeviceHub` and only its random parts are normalised (their
//!   shape is asserted first).
//! * `http-426-tls-required.txt`: the refusal, byte for byte, equal to
//!   `tls::HTTP_426_TLS_REQUIRED`.
//!
//! After an intended change to a frame's shape, regenerate the frame files
//! with `UPDATE_GOLDEN=1 cargo test --test tls_wire_golden` and review the
//! diff; the semantic checks (`json!` values below) still have to hold.
//! `pin-vector.json`, `pair-link-with-fp.json` and the 426 file are never
//! regenerated: they are the contract.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use nostromo::ipc::device_hub::{DeviceHub, Dispatched};
use nostromo::ipc::devices::{DeviceKind, DeviceRegistry, DeviceSummary, LastTransport, Secret};
use nostromo::ipc::peer::PeerTrust;
use nostromo::ipc::protocol::{ClientMsg, ServerMsg};
use nostromo::ipc::tls::{self, CertNames, TlsState};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::sync::{broadcast, mpsc};

fn dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/tls")
}

fn read(name: &str) -> String {
    std::fs::read_to_string(dir().join(name)).unwrap_or_else(|e| panic!("{name}: {e}"))
}

fn json_of(name: &str) -> Value {
    serde_json::from_str(&read(name)).unwrap_or_else(|e| panic!("{name}: {e}"))
}

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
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

/// `msg` renders to the committed file byte for byte, and the file decodes
/// back to the same bytes.
fn check<T: serde::Serialize + serde::de::DeserializeOwned>(name: &str, msg: &T) {
    let want = rendered(msg);
    if updating() {
        std::fs::write(dir().join(name), &want).unwrap();
        return;
    }
    let have = read(name);
    assert!(
        have == want,
        "{name} no longer matches what the daemon produces (regenerate with UPDATE_GOLDEN=1 \
         cargo test --test tls_wire_golden if intended).\n--- committed:\n{have}\n--- produced:\n{want}"
    );
    let back: T = serde_json::from_str(&have).unwrap_or_else(|e| panic!("{name} decodes: {e}"));
    assert_eq!(rendered(&back), have, "{name} round-trips");
}

fn at(s: &str) -> DateTime<Utc> {
    s.parse().unwrap()
}

// ── the pin ───────────────────────────────────────────────────────────────────

#[test]
fn the_pin_and_fingerprint_of_the_fixed_key_match_the_vector() {
    let v = json_of("pin-vector.json");
    let point = unhex(v["public_key_x963_hex"].as_str().unwrap());
    assert_eq!(point.len(), 65);
    assert_eq!(point[0], 0x04, "an uncompressed point");

    let spki = tls::spki_for_point(&point);
    assert_eq!(spki, unhex(v["spki_der_hex"].as_str().unwrap()));
    assert_eq!(&spki[..26], &tls::SPKI_P256_PREFIX[..]);
    assert_eq!(tls::pin_of_spki(&spki), v["pin"].as_str().unwrap());
    assert_eq!(
        tls::fingerprint_of_spki(&spki),
        v["fingerprint"].as_str().unwrap()
    );
    // The vector's pin is url-safe (it has a '-'), so a standard-alphabet or
    // padded encoding cannot pass by luck.
    let pin = v["pin"].as_str().unwrap();
    let b64 = pin.strip_prefix("sha256/").expect("the sha256/ prefix");
    assert!(b64.contains('-'), "{pin}");
    assert!(
        !b64.contains('+') && !b64.contains('/') && !b64.contains('='),
        "{pin}"
    );
    assert_eq!(b64.len(), 43);
}

#[test]
fn the_pairing_link_with_fp_is_the_old_link_with_the_pin_appended() {
    let link = json_of("pair-link-with-fp.json");
    let vector = json_of("pin-vector.json");
    let fp = link["fp"].as_str().unwrap();
    assert_eq!(format!("sha256/{fp}"), link["pin"].as_str().unwrap());
    assert_eq!(link["pin"], vector["pin"]);
    assert_eq!(link["fingerprint"], vector["fingerprint"]);
    assert_eq!(link["v"], json!(1));
    assert_eq!(
        link["url"].as_str().unwrap(),
        format!(
            "nostromo://pair?v=1&host={}&port={}&code={}&fp={fp}",
            link["host"].as_str().unwrap(),
            link["port"],
            link["code"].as_str().unwrap()
        )
    );
}

// ── a real hub, to take the frames from ───────────────────────────────────────

struct World {
    _tmp: TempDir,
    registry: Arc<DeviceRegistry>,
    hub: Arc<DeviceHub>,
    identity: tls::Identity,
    _broadcast: broadcast::Receiver<ServerMsg>,
}

fn world() -> World {
    let tmp = TempDir::new().unwrap();
    let registry = Arc::new(DeviceRegistry::load(tmp.path().join("devices.json")).unwrap());
    let hub = DeviceHub::new(
        Arc::clone(&registry),
        Duration::from_secs(300),
        "192.168.1.20".into(),
        47101,
    );
    let (tx, rx) = broadcast::channel(64);
    hub.set_broadcast(tx);
    let identity = tls::load_or_create(
        &tmp.path().join("tls"),
        &CertNames::for_listener("192.168.1.20", "192.168.1.20:47101".parse().unwrap()),
        Utc::now(),
    )
    .unwrap()
    .identity;
    hub.set_tls(TlsState::new(identity.clone()));
    World {
        _tmp: tmp,
        registry,
        hub,
        identity,
        _broadcast: rx,
    }
}

impl World {
    fn dispatch(
        &self,
        msg: ClientMsg,
        trust: PeerTrust,
        device: Option<&str>,
        secure: bool,
    ) -> ServerMsg {
        let (reply, mut rx) = mpsc::unbounded_channel();
        let done = self
            .hub
            .dispatch_on(&msg, trust, device, secure, "conn", &reply);
        assert_eq!(done, Dispatched::Handled, "{msg:?}");
        rx.try_recv().expect("an answer")
    }
}

#[tokio::test]
async fn device_pairing_with_the_fingerprint_matches_its_golden_file_and_the_hubs_frame() {
    let w = world();
    let made = w.dispatch(
        ClientMsg::DevicePairStart {
            request_id: "r1".into(),
            name_hint: None,
            satellite: None,
            admin: None,
            egress: None,
            origin: None,
        },
        PeerTrust::LocalOther,
        None,
        false,
    );
    let vector = json_of("pin-vector.json");
    let fixed_url = json_of("pair-link-with-fp.json")["url"]
        .as_str()
        .unwrap()
        .to_string();
    let normalised = match made {
        ServerMsg::DevicePairing {
            request_id,
            pairing_id,
            code,
            server_url,
            expires_at,
            server_fingerprint,
        } => {
            assert_eq!(request_id, "r1");
            assert!(!pairing_id.is_empty());
            assert!(
                code.len() == 6 && code.chars().all(|c| c.is_ascii_digit()),
                "{code}"
            );
            let fp = w.identity.pin().strip_prefix("sha256/").unwrap();
            assert_eq!(
                server_url,
                format!("nostromo://pair?v=1&host=192.168.1.20&port=47101&code={code}&fp={fp}")
            );
            assert_eq!(
                server_fingerprint.as_deref(),
                Some(w.identity.fingerprint())
            );
            assert!(expires_at > Utc::now());
            ServerMsg::DevicePairing {
                request_id,
                pairing_id: "p1".into(),
                code: "123456".into(),
                server_url: fixed_url,
                expires_at: at("2026-11-25T12:05:00Z"),
                server_fingerprint: Some(vector["fingerprint"].as_str().unwrap().into()),
            }
        }
        other => panic!("not a pairing: {other:?}"),
    };
    check("server-device-pairing-fingerprint.json", &normalised);
    assert_eq!(
        json_of("server-device-pairing-fingerprint.json"),
        json!({
            "type": "device_pairing",
            "request_id": "r1",
            "pairing_id": "p1",
            "code": "123456",
            "server_url": "nostromo://pair?v=1&host=192.168.1.20&port=47101&code=123456&fp=rhiRHf52-8ly7bTSm8h2Ybx-R5K3wjN8fy8IVWSSWAM",
            "expires_at": "2026-11-25T12:05:00Z",
            "server_fingerprint": "AE18 911D FE76 FBC9",
        })
    );
}

#[tokio::test]
async fn device_token_rotated_matches_its_golden_file_and_the_hubs_frame() {
    let w = world();
    let phone = w
        .registry
        .redeem("iPhone", DeviceKind::Iphone, None, None)
        .unwrap();
    let rotate = ClientMsg::DeviceRotateToken {
        request_id: "r1".into(),
    };
    // Over plaintext: refused, nothing issued.
    match w.dispatch(
        rotate.clone(),
        PeerTrust::Paired,
        Some(&phone.device_id),
        false,
    ) {
        ServerMsg::DeviceAdminError { request_id, reason } => {
            assert_eq!(request_id, "r1");
            assert_eq!(reason, "tls_required");
        }
        other => panic!("rotated over plaintext: {other:?}"),
    }
    let made = w.dispatch(rotate, PeerTrust::Paired, Some(&phone.device_id), true);
    let normalised = match made {
        ServerMsg::DeviceTokenRotated { request_id, token } => {
            assert_eq!(request_id, "r1");
            assert_eq!(token.0.len(), 43, "32 random bytes, base64url");
            assert!(token
                .0
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'));
            assert_ne!(token.0, phone.token);
            assert_eq!(
                format!("{token:?}"),
                "Secret(<redacted>)",
                "Debug never prints it"
            );
            ServerMsg::DeviceTokenRotated {
                request_id,
                token: Secret("TOKEN-PLACEHOLDER-0123456789abcdefghijklmno".into()),
            }
        }
        other => panic!("not a rotation: {other:?}"),
    };
    check("server-device-token-rotated.json", &normalised);
    assert_eq!(
        json_of("server-device-token-rotated.json"),
        json!({
            "type": "device_token_rotated",
            "request_id": "r1",
            "token": "TOKEN-PLACEHOLDER-0123456789abcdefghijklmno",
        })
    );
}

#[test]
fn device_rotate_token_matches_its_golden_file() {
    check(
        "client-device-rotate-token.json",
        &ClientMsg::DeviceRotateToken {
            request_id: "r1".into(),
        },
    );
    assert_eq!(
        json_of("client-device-rotate-token.json"),
        json!({"type": "device_rotate_token", "request_id": "r1"})
    );
}

fn summary(v: Value) -> DeviceSummary {
    serde_json::from_value(v).unwrap()
}

#[test]
fn a_device_list_with_last_transport_matches_its_golden_file() {
    let phone = |id: &str, name: &str, kind: &str, seen: Value, connected: bool| {
        json!({
            "id": id, "name": name, "kind": kind, "paired_at": "2026-11-20T10:00:00Z",
            "last_seen_at": seen, "connected": connected, "tier": "watch",
        })
    };
    let mut d1 = summary(phone(
        "dev_1",
        "Ada's iPhone",
        "iphone",
        json!("2026-11-25T09:30:00Z"),
        true,
    ));
    d1.last_transport = Some(LastTransport::Tls);
    let mut d2 = summary(phone(
        "dev_2",
        "Ada's iPad",
        "ipad",
        json!("2026-11-24T18:00:00Z"),
        false,
    ));
    d2.last_transport = Some(LastTransport::Plain);
    let d3 = summary(phone("dev_3", "Old iPhone", "iphone", Value::Null, false));
    assert_eq!(d3.last_transport, None);
    let mut host = summary(json!({
        "id": "host_1", "name": "kobe", "kind": "satellite", "paired_at": "2026-11-20T10:00:00Z",
        "last_seen_at": "2026-11-25T09:00:00Z", "connected": true,
        "admin": "revoke_only", "egress": "work",
    }));
    host.last_transport = Some(LastTransport::Tls);
    check(
        "server-device-list-last-transport.json",
        &ServerMsg::Devices {
            devices: vec![d1, d2, d3],
            hosts: vec![host],
        },
    );
    let file = json_of("server-device-list-last-transport.json");
    assert_eq!(file["devices"][0]["last_transport"], "tls");
    assert_eq!(file["devices"][1]["last_transport"], "plain");
    assert!(
        file["devices"][2].get("last_transport").is_none(),
        "absent, not null"
    );
    assert_eq!(file["hosts"][0]["last_transport"], "tls");
}

#[test]
fn a_last_transport_from_a_newer_daemon_decodes_as_unknown() {
    let mut v = json_of("server-device-list-last-transport.json");
    v["devices"][0]["last_transport"] = json!("quic");
    let msg: ServerMsg = serde_json::from_value(v).expect("a newer value still decodes");
    match msg {
        ServerMsg::Devices { devices, .. } => {
            assert_eq!(devices[0].last_transport, Some(LastTransport::Unknown));
            assert_eq!(devices[1].last_transport, Some(LastTransport::Plain));
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn the_426_refusal_is_the_committed_bytes() {
    let file = std::fs::read(dir().join("http-426-tls-required.txt")).unwrap();
    assert_eq!(tls::HTTP_426_TLS_REQUIRED, file.as_slice());
    let text = std::str::from_utf8(&file).unwrap();
    let (head, body) = text.split_once("\r\n\r\n").unwrap();
    assert_eq!(body, r#"{"error":"tls_required"}"#);
    assert!(head.starts_with("HTTP/1.1 426 Upgrade Required\r\n"));
    assert!(head.contains(&format!("\r\nContent-Length: {}", body.len())));
    for line in [
        "Content-Type: application/json",
        "Cache-Control: no-store",
        "Connection: close",
        "X-Nostromo-Refused: tls_required",
    ] {
        assert!(head.contains(&format!("\r\n{line}")), "{line}");
    }
    assert!(
        !head.contains("WWW-Authenticate"),
        "never an auth challenge"
    );
}
