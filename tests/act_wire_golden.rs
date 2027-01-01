//! The golden frames of the device **Act tier**, in both directions.
//!
//! `tests/fixtures/act/*.json` is the exact bytes serde produces for the frames
//! built below: the `client-*` files are what a phone, the Mac app or a
//! satellite must SEND (`ClientMsg`), the `frame-*` files what they must
//! DECODE (`ServerMsg`). The Swift tests (slice 4) read the same files, so they
//! are never edited by hand: after an intended change to the wire shape,
//! regenerate them with
//!
//!   UPDATE_GOLDEN=1 cargo test --test act_wire_golden
//!
//! and review the diff (the Swift side must still send and decode them).
//!
//! **Where each frame comes from.** Wherever the daemon has a code path that
//! produces a frame, the fixture is that frame: a real `DeviceHub` and
//! `DeviceRegistry` are driven through a raise, a confirm, a satellite's
//! report, a contest, three bad proofs and a lapse, and the frames the hub
//! sends are taken as they are (`act_state_for`/`attach_sender` states and
//! offers, `roster_msg`, `dispatch(DeviceList)` lists, the broadcast admin
//! errors); the satellite's views and its report come from a real
//! `AcceptanceStore`. Only what no code path produces on its own is written by
//! hand: the verbs the phone and the Mac app send.
//!
//! **What is normalised.** A few fields are random or wall-clock by nature and
//! are replaced by a fixed placeholder (the *shape* of the real value is
//! asserted first, so a change in shape still fails): `grant_id`, `challenge`,
//! `expires_at`, `server_time_ms`, the roster's `boot` and `seq`, the device
//! ids and `paired_at`. The keys are fixed throwaway P-256 keys, so every
//! `key_id` and fingerprint in the files is a real, stable value.
//!
//! **Two frames cannot round-trip.** A tier or an alert a *newer* daemon
//! sends decodes to `Unknown` and is written back as `unknown`, so
//! `frame-*-from-the-future.json` are checked for what they decode to, not for
//! being re-encoded.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine;
use chrono::{DateTime, TimeZone, Utc};
use nostromo::ipc::act::acceptances::AcceptanceStore;
use nostromo::ipc::act::{AcceptedDevice, ActAlert, ActTier, ActTierChange};
use nostromo::ipc::device_hub::{DeviceHub, Dispatched};
use nostromo::ipc::devices::{DeviceKind, DeviceRegistry, DeviceSummary, Egress, SatelliteAdmin};
use nostromo::ipc::peer::PeerTrust;
use nostromo::ipc::protocol::{ClientMsg, ServerMsg};
use nostromo::ipc::uplink_wire::UplinkFrame;
use ring::rand::SystemRandom;
use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_ASN1_SIGNING};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tokio::sync::{broadcast, mpsc};

// ── fixed keys, and the contract's arithmetic written out independently ───────

/// Two throwaway P-256 keys (PKCS#8, standard base64), made once with openssl
/// for these fixtures. They protect nothing.
const KEY_A_PKCS8: &str = "MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQg3uWW+2k0yvRFEVkK+g3tNvCd/63xHo/Yl3J9DIjAe7+hRANCAASyDKt9yOgwtdQjjVC3mLz+QmTmKmIFOSHyis8sc9TyLd+saTJ2xtJEeNTn6YeHvOxak+RC0e1LOsc5X2TjKrre";
const KEY_B_PKCS8: &str = "MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQgn+k1FWYjWoPlp8t4q5nflyy6rGtA+EwEyV47Rz8doHqhRANCAATEbZpgnPxAirYuzwpiWZzUqRILMNKnvXnsqIl5aPFzJ3PZprNSfpDqOn2OeizeXSUgUpSo94fzS89pGTJgQLaD";

/// A signature-shaped placeholder (DER: 30 44 02 20 .. 02 20 ..): a real
/// signature is random for every signing, so the fixture cannot hold one.
const SIGNATURE_PLACEHOLDER: &str =
    "MEQCIAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8gAiAhIiMkJSYnKCkqKywtLi8wMTIzNDU2Nzg5Ojs8PT4_QA";

struct Key {
    pair: EcdsaKeyPair,
    rng: SystemRandom,
}

impl Key {
    fn fixed(pkcs8_b64: &str) -> Self {
        let rng = SystemRandom::new();
        let der = STANDARD.decode(pkcs8_b64).unwrap();
        let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &der, &rng).unwrap();
        Self { pair, rng }
    }

    fn public_bytes(&self) -> Vec<u8> {
        self.pair.public_key().as_ref().to_vec()
    }

    fn public_b64(&self) -> String {
        URL_SAFE_NO_PAD.encode(self.public_bytes())
    }

    fn key_id(&self) -> String {
        URL_SAFE_NO_PAD.encode(Sha256::digest(self.public_bytes()))[..16].to_string()
    }

    fn fingerprint(&self) -> String {
        let digest = Sha256::digest(self.public_bytes());
        let hex: String = digest[..8].iter().map(|b| format!("{b:02X}")).collect();
        format!(
            "{} {} {} {}",
            &hex[..4],
            &hex[4..8],
            &hex[8..12],
            &hex[12..]
        )
    }

    fn proof_for(&self, device_id: &str, grant_id: &str, challenge: &str) -> String {
        let msg = format!(
            "nostromo-act-grant/1\n{device_id}\n{grant_id}\n{challenge}\n{}",
            self.key_id()
        );
        URL_SAFE_NO_PAD.encode(self.pair.sign(&self.rng, msg.as_bytes()).unwrap().as_ref())
    }
}

// ── placeholders ──────────────────────────────────────────────────────────────

fn at(day: u32, h: u32, m: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, day, h, m, 0).unwrap()
}

/// 22 characters, like a real grant id.
fn grant_id() -> String {
    format!("{:0<22}", "grant-")
}

/// 43 characters (32 bytes in base64url), like a real challenge.
fn challenge() -> String {
    format!("{:0<43}", "challenge-")
}

const SERVER_TIME_MS: u64 = 1_795_000_000_000;

/// Sixteen characters, like a real boot nonce.
fn boot() -> String {
    "0123456789abcdef".to_string()
}

// ── a daemon to take the real frames from ────────────────────────────────────

struct World {
    _dir: TempDir,
    registry: Arc<DeviceRegistry>,
    hub: Arc<DeviceHub>,
    broadcast: broadcast::Receiver<ServerMsg>,
}

fn world() -> World {
    let dir = TempDir::new().unwrap();
    let registry = Arc::new(DeviceRegistry::load(dir.path().join("devices.json")).unwrap());
    let hub = DeviceHub::new(
        Arc::clone(&registry),
        Duration::from_secs(300),
        "127.0.0.1".into(),
        1,
    );
    let (tx, broadcast) = broadcast::channel(256);
    hub.set_broadcast(tx);
    World {
        _dir: dir,
        registry,
        hub,
        broadcast,
    }
}

type Frames = mpsc::UnboundedReceiver<ServerMsg>;

/// The next frame `pred` accepts (earlier ones are skipped).
async fn take(rx: &mut Frames, what: &str, pred: impl Fn(&ServerMsg) -> bool) -> ServerMsg {
    loop {
        match tokio::time::timeout(Duration::from_secs(5), rx.recv()).await {
            Ok(Some(m)) if pred(&m) => return m,
            Ok(Some(_)) => {}
            other => panic!("no {what}: {other:?}"),
        }
    }
}

async fn take_broadcast(
    rx: &mut broadcast::Receiver<ServerMsg>,
    what: &str,
    pred: impl Fn(&ServerMsg) -> bool,
) -> ServerMsg {
    loop {
        match tokio::time::timeout(Duration::from_secs(5), rx.recv()).await {
            Ok(Ok(m)) if pred(&m) => return m,
            Ok(Ok(_)) => {}
            other => panic!("no {what}: {other:?}"),
        }
    }
}

fn is_state(m: &ServerMsg) -> bool {
    matches!(m, ServerMsg::DeviceActState { .. })
}

fn is_offer(m: &ServerMsg) -> bool {
    matches!(m, ServerMsg::DeviceActOffer { .. })
}

impl World {
    fn phone(&self, name: &str, kind: DeviceKind) -> String {
        self.registry
            .redeem(name, kind, None, None)
            .unwrap()
            .device_id
    }

    /// A device's live connection: what the hub sends it arrives on the receiver.
    fn connect(&self, id: &str) -> (Frames, nostromo::ipc::device_hub::SenderGuard) {
        let (tx, rx) = mpsc::unbounded_channel();
        let guard = self.hub.attach_sender(id, tx);
        (rx, guard)
    }

    /// `nostromo device act`'s verb, from a local peer.
    fn raise(&self, id: &str) {
        self.set_tier(id, ActTierChange::Act);
    }

    fn set_tier(&self, id: &str, tier: ActTierChange) {
        let (reply, _unread) = mpsc::unbounded_channel();
        let done = self.hub.dispatch(
            &ClientMsg::DeviceSetTier {
                request_id: "r1".into(),
                device: id.into(),
                tier,
            },
            PeerTrust::LocalOther,
            None,
            "conn",
            &reply,
        );
        assert_eq!(done, Dispatched::Handled);
    }

    /// The device's confirm, as its own connection sends it. The hub's replies
    /// to that connection arrive on the returned receiver.
    fn confirm(&self, id: &str, grant_id: &str, public_key: &str, signature: &str) -> Frames {
        let (reply, rx) = mpsc::unbounded_channel();
        let done = self.hub.act_dispatch(
            &ClientMsg::DeviceActConfirm {
                grant_id: grant_id.to_string(),
                public_key: public_key.to_string(),
                signature: signature.to_string(),
            },
            PeerTrust::Paired,
            Some(id),
            "conn",
            &reply,
        );
        assert_eq!(done, Dispatched::Handled);
        rx
    }

    fn list(&self) -> ServerMsg {
        let (reply, mut rx) = mpsc::unbounded_channel();
        let done = self.hub.dispatch(
            &ClientMsg::DeviceList {
                request_id: "r9".into(),
            },
            PeerTrust::LocalOther,
            None,
            "conn",
            &reply,
        );
        assert_eq!(done, Dispatched::Handled);
        rx.try_recv().expect("the device list")
    }
}

/// `(grant_id, challenge, expires_at)` of an offer, after checking its shape.
fn offer_parts(m: &ServerMsg) -> (String, String, DateTime<Utc>) {
    match m {
        ServerMsg::DeviceActOffer {
            grant_id,
            challenge,
            expires_at,
        } => {
            assert_eq!(grant_id.len(), 22, "{grant_id}");
            assert_eq!(challenge.len(), 43, "{challenge}");
            assert!(grant_id
                .chars()
                .chain(challenge.chars())
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'));
            (grant_id.clone(), challenge.clone(), *expires_at)
        }
        other => panic!("not an offer: {other:?}"),
    }
}

fn normalised_offer(m: ServerMsg) -> ServerMsg {
    offer_parts(&m);
    ServerMsg::DeviceActOffer {
        grant_id: grant_id(),
        challenge: challenge(),
        expires_at: at(30, 12, 10),
    }
}

fn normalised_state(m: ServerMsg) -> ServerMsg {
    match m {
        ServerMsg::DeviceActState {
            tier,
            key_id,
            hosts_accepted,
            server_time_ms,
            alert,
        } => {
            assert!(server_time_ms > 1_700_000_000_000, "{server_time_ms}");
            ServerMsg::DeviceActState {
                tier,
                key_id,
                hosts_accepted,
                server_time_ms: SERVER_TIME_MS,
                alert,
            }
        }
        other => panic!("not a state: {other:?}"),
    }
}

fn normalised_summary(mut d: DeviceSummary, id: &str) -> DeviceSummary {
    d.id = id.to_string();
    d.paired_at = at(20, 10, 0);
    d
}

// ── every frame, as the daemon produces it ───────────────────────────────────

struct Fixtures {
    client: Vec<(&'static str, ClientMsg)>,
    server: Vec<(&'static str, ServerMsg)>,
    /// Frames a newer daemon sends, written from a real frame with one value
    /// this build does not know. Decode-only: see the module docs.
    future: Vec<(&'static str, Value)>,
}

async fn fixtures() -> Fixtures {
    let (key_a, key_b) = (Key::fixed(KEY_A_PKCS8), Key::fixed(KEY_B_PKCS8));

    // ── a primary with three phones: one on Act, one raised, one on Watch ───
    let w = world();
    let ada = w.phone("Ada's iPhone", DeviceKind::Iphone);
    let ipad = w.phone("Ada's iPad", DeviceKind::Ipad);
    let _old = w.phone("Old iPhone", DeviceKind::Iphone);
    let (mut ada_rx, _ada_conn) = w.connect(&ada);
    let watch_state = take(&mut ada_rx, "the first state", is_state).await;

    w.raise(&ada);
    let offer = take(&mut ada_rx, "the offer", is_offer).await;
    let pending_state = take(&mut ada_rx, "the pending state", is_state).await;
    let (grant, chal, _) = offer_parts(&offer);

    w.confirm(
        &ada,
        &grant,
        &key_a.public_b64(),
        &key_a.proof_for(&ada, &grant, &chal),
    );
    let act_state = take(&mut ada_rx, "the Act state", |m| {
        matches!(
            m,
            ServerMsg::DeviceActState {
                tier: ActTier::Act,
                ..
            }
        )
    })
    .await;
    // What a personal satellite is sent now.
    let roster = match w.hub.roster_msg() {
        ServerMsg::DeviceActRoster {
            boot: b,
            seq,
            devices,
        } => {
            assert_eq!(b.len(), 16, "{b}");
            assert!(seq > 0);
            ServerMsg::DeviceActRoster {
                boot: boot(),
                seq: 7,
                devices: devices
                    .into_iter()
                    .map(|mut e| {
                        assert_eq!(e.device_id, ada);
                        e.device_id = "dev_1".into();
                        e
                    })
                    .collect(),
            }
        }
        other => panic!("not a roster: {other:?}"),
    };

    // A personal satellite connects and reports it accepted Ada's iPhone.
    let sat = w
        .registry
        .redeem_with_egress(
            "sendai",
            DeviceKind::Satellite,
            Some(SatelliteAdmin::Full),
            Some(Egress::Personal),
            None,
        )
        .unwrap()
        .device_id;
    let (up, _up_rx) = mpsc::unbounded_channel::<UplinkFrame>();
    w.hub.router().register("sendai", Egress::Personal, up);
    let (reply, _unread) = mpsc::unbounded_channel();
    w.hub.dispatch(
        &ClientMsg::DeviceAcceptancesReport {
            accepted: vec![AcceptedDevice {
                device_id: ada.clone(),
                key_id: key_a.key_id(),
            }],
        },
        PeerTrust::Satellite {
            admin: SatelliteAdmin::Full,
        },
        Some(&sat),
        "uplink",
        &reply,
    );
    let hosts_state = take(&mut ada_rx, "the state naming the host", |m| {
        matches!(m, ServerMsg::DeviceActState { hosts_accepted, .. } if !hosts_accepted.is_empty())
    })
    .await;

    // Another phone is raised and has not answered.
    w.raise(&ipad);
    let devices = match w.list() {
        ServerMsg::Devices { devices, hosts } => ServerMsg::Devices {
            devices: devices
                .into_iter()
                .map(|d| {
                    let id = if d.id == ada {
                        "dev_1"
                    } else if d.id == ipad {
                        "dev_2"
                    } else {
                        "dev_3"
                    };
                    normalised_summary(d, id)
                })
                .collect(),
            hosts: hosts
                .into_iter()
                .map(|d| normalised_summary(d, "host_1"))
                .collect(),
        },
        other => panic!("not a list: {other:?}"),
    };

    // ── the other ways a raise ends: a contest, three bad proofs, a lapse ────
    let mut w2 = world();
    let rival = w2.phone("Ada's iPhone", DeviceKind::Iphone);
    let (mut rival_rx, _rival_conn) = w2.connect(&rival);
    w2.raise(&rival);
    let (g, c, _) = offer_parts(&take(&mut rival_rx, "the offer", is_offer).await);
    w2.confirm(
        &rival,
        &g,
        &key_a.public_b64(),
        &key_a.proof_for(&rival, &g, &c),
    );
    w2.confirm(
        &rival,
        &g,
        &key_b.public_b64(),
        &key_b.proof_for(&rival, &g, &c),
    );
    let contested = take(&mut rival_rx, "the contest", |m| {
        matches!(
            m,
            ServerMsg::DeviceActState {
                alert: Some(ActAlert::Contested),
                ..
            }
        )
    })
    .await;
    let contested_notice = take_broadcast(&mut w2.broadcast, "the contested notice", |m| {
        matches!(m, ServerMsg::DeviceAdminError { .. })
    })
    .await;

    let mut w3 = world();
    let hasty = w3.phone("Ada's iPad", DeviceKind::Ipad);
    let (mut hasty_rx, _hasty_conn) = w3.connect(&hasty);
    w3.raise(&hasty);
    let (g, _, _) = offer_parts(&take(&mut hasty_rx, "the offer", is_offer).await);
    let mut bad_proof_reply = None;
    for _ in 0..3 {
        let mut reply = w3.confirm(&hasty, &g, &key_a.public_b64(), SIGNATURE_PLACEHOLDER);
        bad_proof_reply = Some(
            take(&mut reply, "the refusal", |m| {
                matches!(m, ServerMsg::Error { .. })
            })
            .await,
        );
    }
    let bad_proofs_notice = take_broadcast(&mut w3.broadcast, "the bad-proofs notice", |m| {
        matches!(m, ServerMsg::DeviceAdminError { .. })
    })
    .await;

    let w4 = world();
    w4.registry.set_act_raise_ttl(Duration::from_millis(1));
    let late = w4.phone("Ada's iPhone", DeviceKind::Iphone);
    let (mut late_rx, _late_conn) = w4.connect(&late);
    w4.raise(&late);
    let (g, c, _) = offer_parts(&take(&mut late_rx, "the offer", is_offer).await);
    let started = Instant::now();
    while w4.registry.act_tier(&late, Instant::now()).0 != ActTier::Watch {
        assert!(started.elapsed() < Duration::from_secs(5), "never lapsed");
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    let mut reply = w4.confirm(
        &late,
        &g,
        &key_a.public_b64(),
        &key_a.proof_for(&late, &g, &c),
    );
    let lapsed = take(&mut reply, "the lapsed answer", |m| {
        matches!(
            m,
            ServerMsg::DeviceActState {
                alert: Some(ActAlert::Lapsed),
                ..
            }
        )
    })
    .await;

    // ── a satellite's own views and report ───────────────────────────────────
    let dir = TempDir::new().unwrap();
    let mut store = AcceptanceStore::load(dir.path().join("device-acceptances.json")).unwrap();
    let entries = match &roster {
        ServerMsg::DeviceActRoster { devices, .. } => devices.clone(),
        _ => unreachable!(),
    };
    store.apply_roster(&boot(), 7, &entries).unwrap();
    let pending_view = store.view(None);
    store
        .accept("dev_1", &key_a.key_id(), "ada@studio", at(30, 12, 5))
        .unwrap();
    let accepted_view = store.view(Some("r2".into()));
    let report = store.report();
    let legacy_view = match store.view(Some("r2".into())) {
        ServerMsg::DeviceActAcceptances {
            request_id,
            pending,
            mut accepted,
        } => {
            for a in &mut accepted {
                a.accepted_by = None;
            }
            ServerMsg::DeviceActAcceptances {
                request_id,
                pending,
                accepted,
            }
        }
        _ => unreachable!(),
    };

    // ── what the phone, the Mac app and a satellite send (no code path makes these) ──
    let client = vec![
        (
            "client-device-act-confirm.json",
            ClientMsg::DeviceActConfirm {
                grant_id: grant_id(),
                public_key: key_a.public_b64(),
                signature: SIGNATURE_PLACEHOLDER.to_string(),
            },
        ),
        (
            "client-device-set-tier-act.json",
            ClientMsg::DeviceSetTier {
                request_id: "r1".into(),
                device: "Ada's iPhone".into(),
                tier: ActTierChange::Act,
            },
        ),
        (
            "client-device-set-tier-watch.json",
            ClientMsg::DeviceSetTier {
                request_id: "r2".into(),
                device: "Ada's iPhone".into(),
                tier: ActTierChange::Watch,
            },
        ),
        (
            "client-device-act-accept.json",
            ClientMsg::DeviceActAccept {
                request_id: "r3".into(),
                device_id: "dev_1".into(),
                key_id: key_a.key_id(),
                accept: true,
                operator_nonce: None,
            },
        ),
        (
            "client-device-act-accept-with-nonce.json",
            ClientMsg::DeviceActAccept {
                request_id: "r4".into(),
                device_id: "dev_1".into(),
                key_id: key_a.key_id(),
                accept: true,
                operator_nonce: Some("0123456789abcdef0123456789abcdef".into()),
            },
        ),
        (
            "client-device-act-accept-withdraw.json",
            ClientMsg::DeviceActAccept {
                request_id: "r5".into(),
                device_id: "dev_1".into(),
                key_id: key_a.key_id(),
                accept: false,
                operator_nonce: Some("0123456789abcdef0123456789abcdef".into()),
            },
        ),
        (
            "client-device-act-acceptances-get.json",
            ClientMsg::DeviceActAcceptancesGet {
                request_id: "r6".into(),
                operator_nonce: None,
            },
        ),
        (
            "client-device-act-acceptances-get-with-nonce.json",
            ClientMsg::DeviceActAcceptancesGet {
                request_id: "r7".into(),
                operator_nonce: Some("0123456789abcdef0123456789abcdef".into()),
            },
        ),
        ("client-device-acceptances-report.json", report),
    ];

    let server = vec![
        ("frame-device-act-offer.json", normalised_offer(offer)),
        (
            "frame-device-act-state-watch.json",
            normalised_state(watch_state),
        ),
        (
            "frame-device-act-state-pending.json",
            normalised_state(pending_state),
        ),
        (
            "frame-device-act-state-act.json",
            normalised_state(act_state),
        ),
        (
            "frame-device-act-state-act-hosts-accepted.json",
            normalised_state(hosts_state),
        ),
        (
            "frame-device-act-state-alert-contested.json",
            normalised_state(contested),
        ),
        (
            "frame-device-act-state-alert-lapsed.json",
            normalised_state(lapsed),
        ),
        ("frame-device-act-roster.json", roster),
        ("frame-device-act-acceptances-pending.json", pending_view),
        ("frame-device-act-acceptances-accepted.json", accepted_view),
        (
            "frame-device-act-acceptances-accepted-without-accepted-by.json",
            legacy_view,
        ),
        ("frame-devices-act-tiers.json", devices),
        (
            "frame-device-admin-error-act-contested.json",
            contested_notice,
        ),
        (
            "frame-device-admin-error-act-bad-proofs.json",
            bad_proofs_notice,
        ),
        (
            "frame-error-act-bad-proof.json",
            bad_proof_reply.expect("three refusals"),
        ),
    ];

    // ── what a newer daemon may send: one value this build has never heard of ──
    let state_now = match server
        .iter()
        .find(|(n, _)| *n == "frame-device-act-state-act.json")
    {
        Some((_, m)) => serde_json::to_value(m).unwrap(),
        None => unreachable!(),
    };
    let mut state_from_the_future = state_now;
    state_from_the_future["alert"] = json!("revoked_from_elsewhere");
    let mut devices_from_the_future = serde_json::to_value(
        &server
            .iter()
            .find(|(n, _)| *n == "frame-devices-act-tiers.json")
            .unwrap()
            .1,
    )
    .unwrap();
    devices_from_the_future["devices"][0]["tier"] = json!("supervised");
    let future = vec![
        (
            "frame-device-act-state-alert-from-the-future.json",
            state_from_the_future,
        ),
        (
            "frame-devices-tier-from-the-future.json",
            devices_from_the_future,
        ),
    ];

    Fixtures {
        client,
        server,
        future,
    }
}

// ── checking and regenerating ────────────────────────────────────────────────

fn dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/act")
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
        panic!("{name} is missing ({e}); generate it with UPDATE_GOLDEN=1 cargo test --test act_wire_golden")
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
         regenerate with UPDATE_GOLDEN=1 cargo test --test act_wire_golden and check the \
         Swift fixture tests still pass.\n--- committed:\n{have}\n--- produced:\n{want}"
    );
}

#[tokio::test]
async fn every_client_frame_matches_its_committed_golden_file_byte_for_byte() {
    for (name, msg) in fixtures().await.client {
        check(name, &msg);
    }
}

#[tokio::test]
async fn every_daemon_frame_matches_its_committed_golden_file_byte_for_byte() {
    for (name, msg) in fixtures().await.server {
        check(name, &msg);
    }
}

#[tokio::test]
async fn the_frames_a_newer_daemon_may_send_match_their_committed_files() {
    for (name, value) in fixtures().await.future {
        check(name, &value);
    }
}

#[tokio::test]
async fn the_golden_client_frames_decode_as_the_daemons_own_messages_and_reencode_identically() {
    for (name, _) in fixtures().await.client {
        let text = read(name);
        let msg: ClientMsg = serde_json::from_str(&text)
            .unwrap_or_else(|e| panic!("{name} must decode as a ClientMsg: {e}"));
        assert_eq!(
            serde_json::to_value(&msg).unwrap(),
            serde_json::from_str::<Value>(&text).unwrap(),
            "{name}: decode then encode (as JSON)"
        );
        assert_eq!(rendered(&msg), text, "{name}: decode then encode (as text)");
    }
}

#[tokio::test]
async fn the_golden_daemon_frames_decode_back_and_reencode_identically() {
    for (name, _) in fixtures().await.server {
        let text = read(name);
        let msg: ServerMsg = serde_json::from_str(&text)
            .unwrap_or_else(|e| panic!("{name} must decode as a ServerMsg: {e}"));
        assert_eq!(
            serde_json::to_value(&msg).unwrap(),
            serde_json::from_str::<Value>(&text).unwrap(),
            "{name}: decode then encode (as JSON)"
        );
        assert_eq!(rendered(&msg), text, "{name}: decode then encode (as text)");
    }
}

#[tokio::test]
async fn a_tier_or_an_alert_from_a_newer_daemon_decodes_to_unknown_and_is_never_act() {
    let state: ServerMsg =
        serde_json::from_str(&read("frame-device-act-state-alert-from-the-future.json")).unwrap();
    match state {
        ServerMsg::DeviceActState { tier, alert, .. } => {
            assert_eq!(tier, ActTier::Act, "the rest of the frame still decodes");
            assert_eq!(alert, Some(ActAlert::Unknown));
        }
        other => panic!("{other:?}"),
    }
    let list: ServerMsg =
        serde_json::from_str(&read("frame-devices-tier-from-the-future.json")).unwrap();
    match list {
        ServerMsg::Devices { devices, .. } => {
            assert_eq!(devices[0].tier, Some(ActTier::Unknown));
            assert_ne!(devices[0].tier, Some(ActTier::Act));
            // The rest of the list is unaffected.
            assert_eq!(devices[1].tier, Some(ActTier::Pending));
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn the_fixtures_carry_the_contracts_own_arithmetic_for_the_fixed_key() {
    let key = Key::fixed(KEY_A_PKCS8);
    let f = fixtures().await;
    let frame = |name: &str| -> &ServerMsg {
        &f.server
            .iter()
            .find(|(n, _)| *n == name)
            .unwrap_or_else(|| panic!("{name}"))
            .1
    };
    match frame("frame-device-act-state-act.json") {
        ServerMsg::DeviceActState { key_id, .. } => {
            assert_eq!(key_id.as_deref(), Some(key.key_id().as_str()))
        }
        other => panic!("{other:?}"),
    }
    match frame("frame-devices-act-tiers.json") {
        ServerMsg::Devices { devices, hosts } => {
            assert_eq!(
                devices.iter().map(|d| d.tier).collect::<Vec<_>>(),
                [
                    Some(ActTier::Act),
                    Some(ActTier::Pending),
                    Some(ActTier::Watch)
                ]
            );
            assert_eq!(
                devices[0].act_key_fingerprint.as_deref(),
                Some(key.fingerprint().as_str())
            );
            assert_eq!(key.fingerprint().len(), 19, "16 digits, three spaces");
            assert!(devices[1..].iter().all(|d| d.act_key_fingerprint.is_none()));
            assert!(hosts[0].tier.is_none());
        }
        other => panic!("{other:?}"),
    }
    match frame("frame-device-act-roster.json") {
        ServerMsg::DeviceActRoster { devices, .. } => {
            assert_eq!(devices[0].public_key, key.public_b64());
            assert_eq!(devices[0].key_id, key.key_id());
        }
        other => panic!("{other:?}"),
    }
    match frame("frame-device-act-acceptances-pending.json") {
        ServerMsg::DeviceActAcceptances { pending, .. } => {
            assert_eq!(pending[0].fingerprint, key.fingerprint());
            assert_eq!(pending[0].key_id, key.key_id());
        }
        other => panic!("{other:?}"),
    }
    match frame("frame-device-act-acceptances-accepted.json") {
        ServerMsg::DeviceActAcceptances { accepted, .. } => {
            assert_eq!(accepted[0].fingerprint, key.fingerprint());
            assert_eq!(accepted[0].key_id, key.key_id());
            assert_eq!(accepted[0].accepted_by.as_deref(), Some("ada@studio"));
        }
        other => panic!("{other:?}"),
    }
    match frame("frame-device-act-state-act-hosts-accepted.json") {
        ServerMsg::DeviceActState { hosts_accepted, .. } => {
            assert_eq!(hosts_accepted.clone(), ["sendai"])
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn no_golden_file_carries_a_credential_or_private_key() {
    let f = fixtures().await;
    let names = f
        .client
        .iter()
        .map(|(n, _)| *n)
        .chain(f.server.iter().map(|(n, _)| *n))
        .chain(f.future.iter().map(|(n, _)| *n));
    for name in names {
        let text = read(name);
        let lower = text.to_lowercase();
        assert!(
            !lower.contains("token") && !lower.contains("secret") && !lower.contains("private"),
            "{name} mentions a credential"
        );
        assert!(
            !text.contains(&KEY_A_PKCS8[40..80]) && !text.contains(&KEY_B_PKCS8[40..80]),
            "{name} holds a private key"
        );
    }
}

/// The device-approvals fixtures `tests/act_approvals_golden.rs` commits here.
const APPROVAL_FIXTURES: &[&str] = &[
    "approval-card-digest-plain-bash.json",
    "approval-card-digest-heredoc.json",
    "approval-card-digest-bash-extras.json",
    "approval-card-digest-edit.json",
    "approval-card-digest-rlo.json",
    "approval-card-digest-non-ascii.json",
    "approval-card-digest-text-omitted.json",
    "approval-card-digest-protected-target.json",
    "client-device-act-approve.json",
    "approve-signed-bytes.json",
    "server-session-approval-card.json",
    "server-session-device-gate-approvals.json",
    "server-device-approvals-state.json",
    "client-device-approvals-set.json",
    "server-device-act-result-approve.json",
    "server-approval-resolved-by-device.json",
    "approval-card-watch-120.json",
    "approval-card-watch-121.json",
    "approval-card-watch-280.json",
    "approval-card-watch-281.json",
    "server-session-approval-card-watch-wrist-limit.json",
    "client-device-act-approve-watch.json",
    "approve-signed-bytes-watch.json",
];

/// The device-decisions fixtures `tests/act_decide_golden.rs` commits here.
const DECIDE_FIXTURES: &[&str] = &[
    "client-device-act-decide.json",
    "client-device-act-decide-dismiss.json",
    "decide-signed-bytes.json",
    "decision-card-digest-basic.json",
    "decision-card-digest-detail-and-choice-detail.json",
    "decision-card-digest-unicode.json",
    "decision-card-digest-combining-marks.json",
    "decision-card-digest-no-deadline.json",
    "decision-card-digest-subsecond-deadline.json",
    "server-decision-request-device-facts.json",
    "server-decision-request-you-may-answer.json",
    "server-decision-resolved-by-device.json",
    "server-device-decision-card.json",
    "server-device-decisions-state.json",
    "client-device-decisions-set.json",
    "server-device-act-result-decide.json",
];

/// The Perri-from-devices fixtures `tests/act_perri_golden.rs` commits here
/// (its `NAMES`).
const PERRI_DEVICE_FIXTURES: &[&str] = &[
    "perri-card-digest-single.json",
    "perri-card-digest-batch-3.json",
    "perri-card-digest-protected.json",
    "perri-card-digest-non-ascii-title.json",
    "perri-card-digest-redacted-reasoning.json",
    "perri-start-signed-bytes.json",
    "perri-decide-signed-bytes.json",
    "client-device-act-perri-start.json",
    "client-device-act-perri-decide.json",
    "server-perri-device-state.json",
    "server-perri-review-text.json",
    "server-perri-review-text-withheld.json",
    "server-device-act-result-perri.json",
];

/// The auto-mode fixtures `tests/perri_auto_golden.rs` commits here (its
/// `ACT_NAMES`).
const PERRI_AUTO_FIXTURES: &[&str] = &[
    "perri-auto-scope-digest-v1.json",
    "perri-auto-scope-digest-v2.json",
    "perri-auto-signed-bytes.json",
    "client-device-act-perri-auto.json",
    "client-device-perri-auto-off.json",
    "server-perri-auto-status.json",
    "server-device-act-result-perri-auto.json",
];

/// The new-session fixtures `tests/act_session_golden.rs` commits here (its
/// `NAMES`).
const SESSION_FIXTURES: &[&str] = &[
    "session-create-signed-bytes.json",
    "client-device-act-session-create.json",
    "server-new-session-options.json",
    "server-device-sessions-card.json",
    "server-device-act-result-session.json",
];

#[tokio::test]
async fn the_fixture_directory_holds_exactly_the_files_built_here() {
    let f = fixtures().await;
    let mut want: Vec<String> = f
        .client
        .iter()
        .map(|(n, _)| n.to_string())
        .chain(f.server.iter().map(|(n, _)| n.to_string()))
        .chain(f.future.iter().map(|(n, _)| n.to_string()))
        // Built by `the_device_activity_vocabulary_matches_the_committed_file`.
        .chain(["activity-vocabulary.json".to_string()])
        // The bytes a phone signs to ask for a watch pairing code; built by
        // `tests/watch_wire_golden.rs`.
        .chain(["pair_watch_signed_bytes.json".to_string()])
        // Built by `tests/act_approvals_golden.rs`.
        .chain(APPROVAL_FIXTURES.iter().map(|s| s.to_string()))
        // Built by `tests/act_decide_golden.rs`.
        .chain(DECIDE_FIXTURES.iter().map(|s| s.to_string()))
        // Built by `tests/act_perri_golden.rs`.
        .chain(PERRI_DEVICE_FIXTURES.iter().map(|s| s.to_string()))
        // Built by `tests/perri_auto_golden.rs`.
        .chain(PERRI_AUTO_FIXTURES.iter().map(|s| s.to_string()))
        // Built by `tests/act_session_golden.rs`.
        .chain(SESSION_FIXTURES.iter().map(|s| s.to_string()))
        // Built by `images_golden`.
        .chain(images_golden::NAMES.iter().map(|s| s.to_string()))
        // Built by `perri_queue_golden`.
        .chain(perri_queue_golden::NAMES.iter().map(|s| s.to_string()))
        // Perri's review digests: built by `tests/perri_decisions_store.rs`.
        .chain(
            [
                "perri-review-digest-bare-approval.json",
                "perri-review-digest-two-comments.json",
                "perri-review-digest-request-changes.json",
                "perri-review-digest-leave.json",
            ]
            .map(String::from),
        )
        .collect();
    want.sort();
    let mut have: Vec<String> = std::fs::read_dir(dir())
        .expect("fixture directory")
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    have.sort();
    assert_eq!(have, want, "a stale or unlisted fixture");
}

// ── slice 2: send, stop, status and their results ─────────────────────────────
//
// `tests/fixtures/hosts/act/*.json`, for host `studio`. Built through the real
// code paths: the results come from a real satellite `ActExecutor` (with a
// stand-in for the session it writes to), the Act state and offer from the
// real hub above, and the two transcript frames through the satellite's
// `Forwarder::reply` (chat-safe). The send and stop envelopes are signed with
// fixed key A, whose public half is `test_key.pub.json` with the canonical
// bytes each signature covers: Swift signs with the same key and checks its
// bytes against these. A fresh ECDSA signature differs every time, so a signed
// file is checked by verifying its signature with the daemon's own check, then
// comparing everything else byte for byte. Regenerate as above
// (`UPDATE_GOLDEN=1`).

mod slice2 {
    use super::*;
    use nostromo::approvals::broker::DeviceAnswerResult;
    use nostromo::approvals::wire::QuestionAnswer;
    use nostromo::ipc::act::acceptances::Standing;
    use nostromo::ipc::act::activity_log::ActivityLog;
    use nostromo::ipc::act::clock::ActClock;
    use nostromo::ipc::act::executor::{
        ActExecutor, ActTarget, CardView, HeldQuestion, StopResult,
    };
    use nostromo::ipc::act::proof::PublicKey;
    use nostromo::ipc::act::rules::{signed_bytes, Action};
    use nostromo::ipc::act::{ActProof, ActRefusal, ActState};
    use nostromo::ipc::session_manager::{DeviceOutcome, DeviceSender, OutcomeHook};
    use nostromo::ipc::stream_json::{SentFrom, Turn, TurnBlock, TurnDelta};
    use nostromo::model::notes::NoteKind;
    use std::sync::Mutex;

    pub const HOST: &str = "studio";
    pub const DEVICE: &str = "dev_0000000000000000000000";
    const TAG: &str = "cody-1";
    const TEXT: &str = "Run the tests again, please.";
    const CREATED_AT_MS: u64 = 1_795_000_000_000;
    const SEND_ID: &str = "6f1b0f6e-6f0c-4a39-8d55-0c4b1f0a9a11";
    const STOP_ID: &str = "0d6c1a52-3b7e-4c1f-9a0e-2f5d8b6c4e21";
    const UNKNOWN_ID: &str = "9a3e2b10-5c4d-4e6f-8a7b-1c2d3e4f5a6b";
    const TURN_ID: &str = "t7";

    pub fn dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/hosts/act")
    }

    fn read(name: &str) -> String {
        std::fs::read_to_string(dir().join(name)).unwrap_or_else(|e| {
            panic!("{name} is missing ({e}); regenerate with UPDATE_GOLDEN=1 (see the module docs)")
        })
    }

    pub fn check<T: serde::Serialize>(name: &str, msg: &T) {
        let want = rendered(msg);
        if updating() {
            std::fs::create_dir_all(dir()).unwrap();
            std::fs::write(dir().join(name), &want).unwrap();
            return;
        }
        let have = read(name);
        assert!(
            have == want,
            "{name} no longer matches what the daemon produces; regenerate with \
             UPDATE_GOLDEN=1 (see the module docs).\n--- committed:\n{have}\n--- produced:\n{want}"
        );
    }

    /// The canonical bytes, written out from the contract (not from the daemon).
    pub fn canonical(kind: &str, action_id: &str, body: &[u8]) -> String {
        format!(
            "nostromo-act/1\n{kind}\n{DEVICE}\n{HOST}\n{TAG}\n{action_id}\n{CREATED_AT_MS}\n{}",
            URL_SAFE_NO_PAD.encode(Sha256::digest(body))
        )
    }

    fn sign(key: &Key, msg: &str) -> String {
        URL_SAFE_NO_PAD.encode(key.pair.sign(&key.rng, msg.as_bytes()).unwrap().as_ref())
    }

    fn send_msg(sig: String) -> ClientMsg {
        ClientMsg::DeviceActSend {
            host: HOST.into(),
            tag: TAG.into(),
            text: TEXT.into(),
            proof: ActProof {
                action_id: SEND_ID.into(),
                created_at_ms: CREATED_AT_MS,
                sig,
            },
            images: vec![],
        }
    }

    fn stop_msg(sig: String) -> ClientMsg {
        ClientMsg::DeviceActStop {
            host: HOST.into(),
            tag: TAG.into(),
            turn_id: Some(TURN_ID.into()),
            proof: ActProof {
                action_id: STOP_ID.into(),
                created_at_ms: CREATED_AT_MS,
                sig,
            },
        }
    }

    /// The two signed envelopes, freshly signed with key A.
    pub fn signed_envelopes() -> Vec<(&'static str, ClientMsg)> {
        let key = Key::fixed(KEY_A_PKCS8);
        vec![
            (
                "device_act_send.json",
                send_msg(sign(&key, &canonical("send", SEND_ID, TEXT.as_bytes()))),
            ),
            (
                "device_act_stop.json",
                stop_msg(sign(&key, &canonical("stop", STOP_ID, TURN_ID.as_bytes()))),
            ),
        ]
    }

    /// The same text twice: decomposed (`e` + U+0301) and composed (U+00E9). They look the same
    /// and are different bytes; a signer that normalised either would sign the other's bytes.
    pub const TEXT_NFD: &str = "cafe\u{301}";
    pub const TEXT_NFC: &str = "caf\u{e9}";

    /// The grant bytes written out from the contract (not from the daemon), for the offer fixture's
    /// grant id and challenge and the key's id.
    fn grant_canonical(key: &Key) -> String {
        format!(
            "nostromo-act-grant/1\n{DEVICE}\n{}\n{}\n{}",
            grant_id(),
            challenge(),
            key.key_id()
        )
    }

    /// `test_key.pub.json`: its `grant_signature` is made by the golden code's own signer (random
    /// for every signing), so the committed one is VERIFIED with the daemon's own grant check, and
    /// everything else is compared byte for byte.
    pub fn check_key_file() {
        let name = "test_key.pub.json";
        let fresh = public_key_file();
        if updating() {
            return check(name, &fresh);
        }
        let committed: Value = serde_json::from_str(&read(name)).expect("decodes");
        let key = Key::fixed(KEY_A_PKCS8);
        let public = PublicKey::parse(&key.public_b64()).unwrap();
        let canon = committed["grant_canonical"]
            .as_str()
            .expect("grant_canonical");
        assert_eq!(
            canon.as_bytes(),
            nostromo::ipc::act::proof::grant_bytes(
                DEVICE,
                &grant_id(),
                &challenge(),
                &key.key_id()
            )
            .unwrap()
            .as_slice(),
            "{name}: the daemon's grant bytes are the contract's"
        );
        assert!(
            nostromo::ipc::act::proof::verify(
                &public,
                canon.as_bytes(),
                committed["grant_signature"]
                    .as_str()
                    .expect("grant_signature")
            ),
            "{name}: grant_signature does not verify under the test key with the daemon's check"
        );
        let unsigned = |v: &Value| -> String {
            let mut v = v.clone();
            v["grant_signature"] = json!(SIGNATURE_PLACEHOLDER);
            rendered(&v)
        };
        assert_eq!(unsigned(&committed), unsigned(&fresh), "{name}");
    }

    pub fn public_key_file() -> Value {
        let key = Key::fixed(KEY_A_PKCS8);
        json!({
            "grant_id": grant_id(),
            "challenge": challenge(),
            "grant_canonical": grant_canonical(&key),
            "grant_signature": key.proof_for(DEVICE, &grant_id(), &challenge()),
            "text_nfd": TEXT_NFD,
            "text_nfc": TEXT_NFC,
            "send_canonical_nfd": canonical("send", SEND_ID, TEXT_NFD.as_bytes()),
            "send_canonical_nfc": canonical("send", SEND_ID, TEXT_NFC.as_bytes()),
            "device_id": DEVICE,
            "host": HOST,
            "public_key": key.public_b64(),
            "key_id": key.key_id(),
            "fingerprint": key.fingerprint(),
            "send_canonical": canonical("send", SEND_ID, TEXT.as_bytes()),
            "stop_canonical": canonical("stop", STOP_ID, TURN_ID.as_bytes()),
            "answer_canonical": canonical(
                "answer",
                slice3::ANSWER_ID,
                slice3::answer_body().as_bytes()
            ),
        })
    }

    pub fn status_msg() -> ClientMsg {
        ClientMsg::DeviceActStatus {
            host: HOST.into(),
            action_ids: vec![SEND_ID.into(), UNKNOWN_ID.into()],
        }
    }

    /// The session the executor writes to: it keeps each message's hook so
    /// the test can move the message on, and stops what it is told to.
    struct Session {
        hooks: Mutex<Vec<OutcomeHook>>,
        key: PublicKey,
    }

    impl ActTarget for Session {
        fn standing(&self, device_id: &str) -> Standing {
            if device_id == DEVICE {
                Standing::Accepted {
                    key: self.key.clone(),
                    name: "Ada's iPhone".into(),
                    kind: DeviceKind::Iphone,
                }
            } else {
                Standing::NotAccepted
            }
        }
        fn device_name(&self, _: &str) -> Option<String> {
            Some("Ada's iPhone".into())
        }
        fn focus_open(&self, tag: &str) -> bool {
            tag == TAG
        }
        fn focus_label(&self, _: &str) -> Option<String> {
            None
        }
        fn send(
            &self,
            _: &str,
            _: &str,
            _: &[nostromo::ipc::act::images::CheckedImage],
            _: DeviceSender,
            hook: OutcomeHook,
        ) -> anyhow::Result<()> {
            self.hooks.lock().unwrap().push(hook);
            Ok(())
        }
        fn stop(&self, _: &str, _: &str, _: Option<&str>) -> anyhow::Result<StopResult> {
            Ok(StopResult::Stopped)
        }
        fn device_gate(&self, _: &str) -> bool {
            true
        }
        fn held_question(&self, _: &str, _: &str) -> Option<HeldQuestion> {
            None
        }
        fn answer_held(
            &self,
            _: &str,
            _: &str,
            _: Vec<QuestionAnswer>,
            _: &str,
        ) -> DeviceAnswerResult {
            DeviceAnswerResult::NotFound
        }
        fn card(&self, _: &str, _: &str, _: u32) -> Option<CardView> {
            None
        }
    }

    /// A send signed now by `key`, made `ago_ms` before the executor's clock.
    fn live_send(exec: &ActExecutor, key: &Key, id: &str, device: &str, ago_ms: u64) -> ClientMsg {
        live_send_text(exec, key, id, device, ago_ms, TEXT)
    }

    /// [`live_send`] of `text`.
    fn live_send_text(
        exec: &ActExecutor,
        key: &Key,
        id: &str,
        device: &str,
        ago_ms: u64,
        text: &str,
    ) -> ClientMsg {
        let created = exec.clock().wall_ms() - ago_ms;
        let body_hash = URL_SAFE_NO_PAD.encode(Sha256::digest(text.as_bytes()));
        let msg =
            format!("nostromo-act/1\nsend\n{device}\n{HOST}\n{TAG}\n{id}\n{created}\n{body_hash}");
        ClientMsg::DeviceActSend {
            host: HOST.into(),
            tag: TAG.into(),
            text: text.into(),
            proof: ActProof {
                action_id: id.into(),
                created_at_ms: created,
                sig: sign(key, &msg),
            },
            images: vec![],
        }
    }

    fn live_stop(exec: &ActExecutor, key: &Key, id: &str) -> ClientMsg {
        let created = exec.clock().wall_ms();
        let body_hash = URL_SAFE_NO_PAD.encode(Sha256::digest(b""));
        let msg =
            format!("nostromo-act/1\nstop\n{DEVICE}\n{HOST}\n{TAG}\n{id}\n{created}\n{body_hash}");
        ClientMsg::DeviceActStop {
            host: HOST.into(),
            tag: TAG.into(),
            turn_id: None,
            proof: ActProof {
                action_id: id.into(),
                created_at_ms: created,
                sig: sign(key, &msg),
            },
        }
    }

    /// The result frames, from a real executor, with the times fixed after
    /// their shape is checked.
    pub fn results() -> Vec<(&'static str, ServerMsg)> {
        let key = Key::fixed(KEY_A_PKCS8);
        let dir = TempDir::new().unwrap();
        let session = Arc::new(Session {
            hooks: Mutex::new(Vec::new()),
            key: PublicKey::parse(&key.public_b64()).unwrap(),
        });
        let clock = Arc::new(ActClock::default());
        let log_path = dir.path().join("activity.jsonl");
        let (exec, mut outcomes) = ActExecutor::new(
            HOST.into(),
            Egress::Personal,
            Arc::clone(&clock),
            Arc::new(ActivityLog::open(&log_path)),
            session.clone(),
        );
        let said: Arc<Mutex<Vec<ServerMsg>>> = Arc::default();
        let sink = Arc::clone(&said);
        exec.set_reply(Some(Arc::new(move |m| sink.lock().unwrap().push(m))));
        let take = |outcomes: &mut _, what: &str| -> ServerMsg {
            exec.apply_outcomes(outcomes);
            let m = said
                .lock()
                .unwrap()
                .pop()
                .unwrap_or_else(|| panic!("no {what}"));
            normalised_result(m)
        };
        let hook = |i: usize| session.hooks.lock().unwrap()[i].clone();
        let gap = Duration::from_secs(3);

        // Queued, then delivered.
        exec.run(DEVICE, &live_send(&exec, &key, SEND_ID, DEVICE, 0));
        hook(0).fire(DeviceOutcome::Queued);
        let queued = take(&mut outcomes, "queued");
        hook(0).fire(DeviceOutcome::Delivered);
        let delivered = take(&mut outcomes, "delivered");

        // Taken back at the Mac.
        exec.clock().advance(gap);
        let taken_id = "1b2c3d4e-5f60-4a7b-8c9d-0e1f2a3b4c5d";
        exec.run(DEVICE, &live_send(&exec, &key, taken_id, DEVICE, 0));
        hook(1).fire(DeviceOutcome::TakenBack);
        let taken_back = take(&mut outcomes, "taken back");

        // Over the message rate: the next send at once.
        let limited_id = "2c3d4e5f-6071-4b8c-9dae-1f2a3b4c5d6e";
        exec.run(DEVICE, &live_send(&exec, &key, limited_id, DEVICE, 0));
        let rate_limited = take(&mut outcomes, "rate limited");

        // A stop.
        exec.clock().advance(gap);
        exec.run(DEVICE, &live_stop(&exec, &key, STOP_ID));
        let stopped = take(&mut outcomes, "stopped");

        // Too old by the satellite's clock.
        let old_id = "3d4e5f60-7182-4c9d-aebf-2a3b4c5d6e7f";
        exec.run(DEVICE, &live_send(&exec, &key, old_id, DEVICE, 121_000));
        let expired = take(&mut outcomes, "expired");

        // A device this satellite has not accepted.
        let other_id = "4e5f6071-8293-4dae-8fc0-3b4c5d6e7f80";
        exec.run(
            "dev_other",
            &live_send(&exec, &key, other_id, "dev_other", 0),
        );
        let not_accepted = take(&mut outcomes, "not accepted");

        // A status read for an id never received here.
        exec.run(
            DEVICE,
            &ClientMsg::DeviceActStatus {
                host: HOST.into(),
                action_ids: vec![UNKNOWN_ID.into()],
            },
        );
        let unknown = take(&mut outcomes, "unknown");

        // A message that names a file with an `@`: the Claude CLI would read
        // it with no permission prompt, so it stays on the Mac.
        exec.clock().advance(gap);
        let mention_id = "5f607182-93a4-4ebf-9fd1-4c5d6e7f8091";
        exec.run(
            DEVICE,
            &live_send_text(
                &exec,
                &key,
                mention_id,
                DEVICE,
                0,
                "Read @notes.txt and summarise it.",
            ),
        );
        let file_mention = take(&mut outcomes, "file mention");

        // Received, and the daemon stopped before it said more: a second
        // executor on the same log reports it lost, and that it may have gone in.
        exec.clock().advance(gap);
        let lost_id = "6a718293-a4b5-4cd0-8e2f-5d6e7f809102";
        exec.run(DEVICE, &live_send(&exec, &key, lost_id, DEVICE, 0));
        let (restarted, _outcomes) = ActExecutor::new(
            HOST.into(),
            Egress::Personal,
            Arc::clone(&clock),
            Arc::new(ActivityLog::open(&log_path)),
            session.clone(),
        );
        let said_after: Arc<Mutex<Vec<ServerMsg>>> = Arc::default();
        let sink = Arc::clone(&said_after);
        restarted.set_reply(Some(Arc::new(move |m| sink.lock().unwrap().push(m))));
        restarted.run(
            DEVICE,
            &ClientMsg::DeviceActStatus {
                host: HOST.into(),
                action_ids: vec![lost_id.into()],
            },
        );
        let lost = normalised_result(
            said_after
                .lock()
                .unwrap()
                .pop()
                .unwrap_or_else(|| panic!("no lost")),
        );

        for (m, state) in [
            (&queued, ActState::Queued),
            (&delivered, ActState::Delivered),
            (&taken_back, ActState::TakenBack),
            (&rate_limited, ActState::Refused),
            (&stopped, ActState::Stopped),
            (&expired, ActState::Refused),
            (&not_accepted, ActState::Refused),
            (&unknown, ActState::Unknown),
            (&file_mention, ActState::Refused),
            (&lost, ActState::Lost),
        ] {
            assert!(
                matches!(m, ServerMsg::DeviceActResult { state: s, host, .. } if *s == state && host == HOST),
                "{m:?}"
            );
        }
        assert!(
            matches!(
                &file_mention,
                ServerMsg::DeviceActResult {
                    reason: Some(ActRefusal::FileMention),
                    ..
                }
            ),
            "{file_mention:?}"
        );
        assert!(
            matches!(
                &lost,
                ServerMsg::DeviceActResult {
                    reason: Some(ActRefusal::MayHaveReached),
                    ..
                }
            ),
            "{lost:?}"
        );
        vec![
            ("device_act_result.queued.json", queued),
            ("device_act_result.delivered.json", delivered),
            ("device_act_result.taken_back.json", taken_back),
            ("device_act_result.refused.rate_limited.json", rate_limited),
            ("device_act_result.stopped.json", stopped),
            ("device_act_result.refused.expired.json", expired),
            ("device_act_result.refused.not_accepted.json", not_accepted),
            ("device_act_result.unknown.json", unknown),
            ("device_act_result.refused.file_mention.json", file_mention),
            ("device_act_result.lost.json", lost),
        ]
    }

    fn normalised_result(m: ServerMsg) -> ServerMsg {
        match m {
            ServerMsg::DeviceActResult {
                action_id,
                host,
                state,
                reason,
                at_ms,
                server_time_ms,
                by,
                choice,
                revision: None,
                run_id: None,
                tag: None,
            } => {
                assert!(at_ms > 1_700_000_000_000 && server_time_ms > 1_700_000_000_000);
                ServerMsg::DeviceActResult {
                    action_id,
                    host,
                    state,
                    reason,
                    at_ms: SERVER_TIME_MS,
                    server_time_ms: SERVER_TIME_MS,
                    by,
                    choice,
                    revision: None,
                    run_id: None,
                    tag: None,
                }
            }
            other => panic!("not a result: {other:?}"),
        }
    }

    /// The two transcript frames, as a personal satellite answers a routed attach.
    pub fn transcript() -> Vec<(&'static str, ServerMsg)> {
        let mut forwarder = nostromo::ipc::uplink::Forwarder::new(
            HOST.into(),
            Egress::Personal,
            [7u8; 32],
            nostromo::ipc::peer::SensitiveTags::default(),
            vec![],
            None,
        );
        let focus: nostromo::ipc::protocol::FocusMeta = serde_json::from_value(json!({
            "tag": TAG,
            "display_name": "Cody",
            "agent_name": "cody",
            "project_path": "/code/ledger",
            "is_built_in": false,
        }))
        .unwrap();
        forwarder.refresh_registry(&[focus]);
        let turn = Turn {
            id: TURN_ID.into(),
            user_input: TEXT.into(),
            timestamp: None,
            blocks: vec![],
            is_complete: false,
            origin: None,
            user_parts: vec![],
            sent_from: Some(SentFrom {
                device_name: "Ada's iPhone".into(),
                device_kind: DeviceKind::Iphone,
            }),
            image_count: 0,
        };
        let started = forwarder
            .reply(ServerMsg::SessionTurnDelta {
                tag: TAG.into(),
                delta: TurnDelta::TurnStarted { turn },
                host: None,
            })
            .expect("a personal satellite answers with the turn");
        assert!(
            matches!(&started, ServerMsg::SessionTurnDelta { delta: TurnDelta::TurnStarted { turn }, .. }
                if turn.sent_from.as_ref().is_some_and(|f| f.device_name == "Ada's iPhone")),
            "the label survives the chat-safe trim: {started:?}"
        );
        let note = forwarder
            .reply(ServerMsg::SessionTurnDelta {
                tag: TAG.into(),
                delta: TurnDelta::Note {
                    turn_id: Some(TURN_ID.into()),
                    block: TurnBlock::Note {
                        note_kind: NoteKind::StoppedFromDevice,
                        text: "Stopped from Ada's iPhone".into(),
                        ts: at(30, 12, 0),
                        visual: None,
                    },
                },
                host: None,
            })
            .expect("a personal satellite answers with the note");
        vec![
            ("session_turn_delta.turn_started.sent_from.json", started),
            ("session_turn_delta.note.stopped_from_device.json", note),
        ]
    }

    /// Every file this section owns.
    pub fn names(server: &[(&'static str, ServerMsg)]) -> Vec<String> {
        let mut n: Vec<String> = [
            "device_act_send.json",
            "device_act_stop.json",
            "device_act_status.json",
            "test_key.pub.json",
        ]
        .iter()
        .map(|s| s.to_string())
        .chain(server.iter().map(|(n, _)| n.to_string()))
        .collect();
        n.sort();
        n
    }

    /// Check a signed envelope: its signature verifies with the daemon's own
    /// check for host `studio`, and the rest matches what is built here.
    pub fn check_signed(name: &str, fresh: &ClientMsg) {
        if updating() {
            return check(name, fresh);
        }
        let committed: ClientMsg = serde_json::from_str(&read(name)).expect("decodes");
        let key = PublicKey::parse(&Key::fixed(KEY_A_PKCS8).public_b64()).unwrap();
        let action = Action::of(&committed).expect("a signed action");
        assert!(
            action.verify(&key, DEVICE, HOST),
            "{name}: its signature does not verify for {HOST} with the test key"
        );
        assert!(
            !action.verify(&key, DEVICE, "kobe"),
            "{name}: a signature for {HOST} must not verify for another host"
        );
        // The daemon's canonical bytes are the contract's.
        let kind = if name.contains("send") {
            "send"
        } else {
            "stop"
        };
        assert_eq!(
            String::from_utf8(signed_bytes(&action, DEVICE, HOST).unwrap()).unwrap(),
            canonical(kind, &action.proof.action_id, &action.body())
        );
        let unsigned = |m: &ClientMsg| -> String {
            let mut v = serde_json::to_value(m).unwrap();
            v["proof"]["sig"] = json!(SIGNATURE_PLACEHOLDER);
            rendered(&v)
        };
        assert_eq!(unsigned(&committed), unsigned(fresh), "{name}");
    }

    // ── slice 3: answers, and what an attach says about questions, stalls and the gate ──
    //
    // The signed answer is checked like the send and the stop (fixed key A; its
    // canonical bytes are written out in `test_key.pub.json` as
    // `answer_canonical`). The two results come from the same real executor, over
    // a stand-in broker; the five attach frames are what `attach_view::project`
    // says for a held request, an ended one, a question and the switch, each
    // stamped and trimmed by the satellite's `Forwarder::reply`.

    pub mod slice3 {
        use super::*;
        use nostromo::approvals::broker::EndingSummary;
        use nostromo::approvals::wire::ApprovalRequestWire;
        use nostromo::ipc::act::attach_view::{project, stall_id, ViewInput};
        use nostromo::ipc::stream_json::AskOption;

        pub const ANSWER_ID: &str = "7b829304-b5c6-4de1-9f30-6e7f8091a213";
        pub const ANSWER_TOOL_USE_ID: &str = "toolu_01AskDb";
        pub const ANSWER_BLOCK: u32 = 1;
        pub const ANSWER_OPTION: u32 = 1;
        pub const ANSWER_LABEL: &str = "SQLite";
        const QUESTION: &str = "Which database should we use?";
        const PHONE_NAME: &str = "Ada's iPhone";

        /// An answer's signed body, written out from the contract:
        /// `"{tool_use_id or ''}\n{turn_id}\n{block_index}\n{option_index}\n{option_label}"`.
        pub fn answer_body() -> String {
            format!(
                "{ANSWER_TOOL_USE_ID}\n{TURN_ID}\n{ANSWER_BLOCK}\n{ANSWER_OPTION}\n{ANSWER_LABEL}"
            )
        }

        pub const NAMES: [&str; 9] = [
            "device_act_answer.json",
            "device_act_result.answered.json",
            "device_act_result.answered_elsewhere.json",
            "session_question_state.open.json",
            "session_question_state.answered.json",
            "session_approval_stall.waiting.json",
            "session_approval_stall.approved.json",
            "session_approval_stall.denied.json",
            "session_device_gate.closed.json",
        ];

        pub fn answer_msg(sig: String) -> ClientMsg {
            ClientMsg::DeviceActAnswer {
                host: HOST.into(),
                tag: TAG.into(),
                tool_use_id: Some(ANSWER_TOOL_USE_ID.into()),
                turn_id: TURN_ID.into(),
                block_index: ANSWER_BLOCK,
                option_index: ANSWER_OPTION,
                option_label: ANSWER_LABEL.into(),
                proof: ActProof {
                    action_id: ANSWER_ID.into(),
                    created_at_ms: CREATED_AT_MS,
                    sig,
                },
            }
        }

        /// The signed envelope, freshly signed with key A.
        pub fn signed_envelope() -> ClientMsg {
            let key = Key::fixed(KEY_A_PKCS8);
            answer_msg(sign(
                &key,
                &canonical("answer", ANSWER_ID, answer_body().as_bytes()),
            ))
        }

        /// The held question and what a broker says about it.
        struct Asked {
            key: PublicKey,
            broker_says: Mutex<DeviceAnswerResult>,
        }

        impl ActTarget for Asked {
            fn standing(&self, device_id: &str) -> Standing {
                if device_id == DEVICE {
                    Standing::Accepted {
                        key: self.key.clone(),
                        name: PHONE_NAME.into(),
                        kind: DeviceKind::Iphone,
                    }
                } else {
                    Standing::NotAccepted
                }
            }
            fn device_name(&self, _: &str) -> Option<String> {
                Some(PHONE_NAME.into())
            }
            fn focus_open(&self, tag: &str) -> bool {
                tag == TAG
            }
            fn focus_label(&self, _: &str) -> Option<String> {
                None
            }
            fn send(
                &self,
                _: &str,
                _: &str,
                _: &[nostromo::ipc::act::images::CheckedImage],
                _: DeviceSender,
                _: OutcomeHook,
            ) -> anyhow::Result<()> {
                panic!("an answer to a held question is never sent as a message")
            }
            fn stop(&self, _: &str, _: &str, _: Option<&str>) -> anyhow::Result<StopResult> {
                panic!("an answer never stops a turn")
            }
            fn device_gate(&self, _: &str) -> bool {
                true
            }
            fn held_question(&self, _: &str, tool_use_id: &str) -> Option<HeldQuestion> {
                (tool_use_id == ANSWER_TOOL_USE_ID).then(|| HeldQuestion {
                    question: Some((QUESTION.into(), vec!["Postgres".into(), "SQLite".into()])),
                })
            }
            fn answer_held(
                &self,
                _: &str,
                _: &str,
                _: Vec<QuestionAnswer>,
                _: &str,
            ) -> DeviceAnswerResult {
                self.broker_says.lock().unwrap().clone()
            }
            fn card(&self, _: &str, _: &str, _: u32) -> Option<CardView> {
                None
            }
        }

        /// An answer signed by `key` now, on the executor's clock.
        fn live_answer(exec: &ActExecutor, key: &Key, id: &str) -> ClientMsg {
            let created = exec.clock().wall_ms();
            let msg = format!(
                "nostromo-act/1\nanswer\n{DEVICE}\n{HOST}\n{TAG}\n{id}\n{created}\n{}",
                URL_SAFE_NO_PAD.encode(Sha256::digest(answer_body().as_bytes()))
            );
            ClientMsg::DeviceActAnswer {
                host: HOST.into(),
                tag: TAG.into(),
                tool_use_id: Some(ANSWER_TOOL_USE_ID.into()),
                turn_id: TURN_ID.into(),
                block_index: ANSWER_BLOCK,
                option_index: ANSWER_OPTION,
                option_label: ANSWER_LABEL.into(),
                proof: ActProof {
                    action_id: id.into(),
                    created_at_ms: created,
                    sig: sign(key, &msg),
                },
            }
        }

        /// The two result frames, from a real executor.
        pub fn results() -> Vec<(&'static str, ServerMsg)> {
            let key = Key::fixed(KEY_A_PKCS8);
            let dir = TempDir::new().unwrap();
            let asked = Arc::new(Asked {
                key: PublicKey::parse(&key.public_b64()).unwrap(),
                broker_says: Mutex::new(DeviceAnswerResult::Applied {
                    outcome: "answered".into(),
                }),
            });
            let clock = Arc::new(ActClock::default());
            let (exec, _outcomes) = ActExecutor::new(
                HOST.into(),
                Egress::Personal,
                Arc::clone(&clock),
                Arc::new(ActivityLog::open(dir.path().join("activity.jsonl"))),
                asked.clone(),
            );
            let said: Arc<Mutex<Vec<ServerMsg>>> = Arc::default();
            let sink = Arc::clone(&said);
            exec.set_reply(Some(Arc::new(move |m| sink.lock().unwrap().push(m))));
            let last = |what: &str| -> ServerMsg {
                normalised_result(
                    said.lock()
                        .unwrap()
                        .last()
                        .cloned()
                        .unwrap_or_else(|| panic!("no {what}")),
                )
            };

            // The device's answer took.
            exec.run(DEVICE, &live_answer(&exec, &key, ANSWER_ID));
            let answered = last("answered");

            // Someone else (this Mac) answered first.
            exec.clock().advance(Duration::from_secs(3));
            *asked.broker_says.lock().unwrap() = DeviceAnswerResult::AlreadyAnswered {
                by: None,
                choice: Some("Postgres".into()),
            };
            let elsewhere_id = "8c93a415-c6d7-4ef2-a041-7f8091a2b324";
            exec.run(DEVICE, &live_answer(&exec, &key, elsewhere_id));
            let answered_elsewhere = last("answered elsewhere");

            let ServerMsg::DeviceActResult {
                state,
                by,
                choice,
                reason,
                host,
                ..
            } = &answered
            else {
                panic!("{answered:?}")
            };
            assert_eq!(
                (
                    *state,
                    by.as_deref(),
                    choice.as_deref(),
                    *reason,
                    host.as_str()
                ),
                (
                    ActState::Answered,
                    Some(PHONE_NAME),
                    Some("SQLite"),
                    None,
                    HOST
                )
            );
            let ServerMsg::DeviceActResult {
                state,
                by,
                choice,
                reason,
                ..
            } = &answered_elsewhere
            else {
                panic!("{answered_elsewhere:?}")
            };
            assert_eq!(
                (*state, by.as_deref(), choice.as_deref(), *reason),
                (
                    ActState::AnsweredElsewhere,
                    Some(HOST),
                    Some("Postgres"),
                    None
                )
            );
            vec![
                ("device_act_result.answered.json", answered),
                (
                    "device_act_result.answered_elsewhere.json",
                    answered_elsewhere,
                ),
            ]
        }

        fn held_bash(request_id: &str, command: &str) -> ApprovalRequestWire {
            wire(
                request_id,
                "toolu_01Bash",
                "Bash",
                json!({ "command": command }),
            )
        }

        fn wire(
            request_id: &str,
            tool_use_id: &str,
            tool: &str,
            input: Value,
        ) -> ApprovalRequestWire {
            let question = tool == "AskUserQuestion";
            let options = if question {
                json!([
                    "allow_once",
                    "deny",
                    "deny_and_stop",
                    "deny_with_note",
                    "answer_questions"
                ])
            } else {
                json!(["allow_once", "deny", "deny_and_stop", "deny_with_note"])
            };
            serde_json::from_value(json!({
                "request_id": request_id,
                "tag": TAG,
                "tool_use_id": tool_use_id,
                "agent": { "name": "cody" },
                "tool_name": tool,
                "display_name": tool,
                "tool_kind": if tool == "Bash" { "bash" } else { "other" },
                "input": input,
                "display": { "lines": [], "invisible_count": 0, "non_ascii_count": 0, "unparsed": false },
                "reason": { "kind": "other", "text": "Claude Code asked for approval" },
                "flags": {
                    "default_to_no": false,
                    "suppress_always_allow_rule": false,
                    "requires_user_interaction": question,
                    "classifier_approvable": false
                },
                "options": options,
                "created_at_ms": 1,
                "deadline_at_ms": 2
            }))
            .unwrap()
        }

        fn question_input() -> Value {
            json!({ "questions": [{
                "question": QUESTION,
                "header": "Database",
                "multiSelect": false,
                "options": [
                    { "label": "Postgres", "description": "Relational" },
                    { "label": "SQLite", "description": "Embedded" }
                ]
            }] })
        }

        fn ended(request_id: &str, outcome: &str) -> EndingSummary {
            EndingSummary {
                request_id: request_id.into(),
                tool_use_id: Some("toolu_01Bash".into()),
                tool_name: "Bash".into(),
                question: false,
                tool: "Bash".into(),
                target: "git".into(),
                outcome: outcome.into(),
                by: None,
                choice: None,
            }
        }

        fn transcript_with_question() -> Vec<Turn> {
            vec![Turn {
                id: TURN_ID.into(),
                user_input: "Set up the store.".into(),
                timestamp: None,
                blocks: vec![
                    TurnBlock::Text {
                        text: "A question first.".into(),
                        parent_tool_use_id: None,
                    },
                    TurnBlock::AskQuestion {
                        question: QUESTION.into(),
                        header: "Database".into(),
                        options: ["Postgres", "SQLite"]
                            .iter()
                            .map(|l| AskOption {
                                label: (*l).into(),
                                description: String::new(),
                                recommended: false,
                            })
                            .collect(),
                        multi_select: false,
                        tool_use_id: Some(ANSWER_TOOL_USE_ID.into()),
                    },
                ],
                is_complete: false,
                origin: None,
                user_parts: vec![],
                sent_from: None,
                image_count: 0,
            }]
        }

        /// The request id the waiting stall's id is made from.
        pub const WAITING_REQUEST: &str = "9f1c2d3e-4a5b-4c6d-8e7f-0a1b2c3d4e5f";

        /// The five attach frames: what `project` says, stamped by the forwarder.
        pub fn attach_frames() -> Vec<(&'static str, ServerMsg)> {
            let mut forwarder = nostromo::ipc::uplink::Forwarder::new(
                HOST.into(),
                Egress::Personal,
                [7u8; 32],
                nostromo::ipc::peer::SensitiveTags::default(),
                vec![],
                None,
            );
            let focus: nostromo::ipc::protocol::FocusMeta = serde_json::from_value(json!({
                "tag": TAG,
                "display_name": "Cody",
                "agent_name": "cody",
                "project_path": "/code/ledger",
                "is_built_in": false,
            }))
            .unwrap();
            forwarder.refresh_registry(&[focus]);
            let turns = transcript_with_question();
            let stamp = |msg: ServerMsg| -> ServerMsg {
                forwarder
                    .reply(msg)
                    .expect("a personal satellite answers with it")
            };
            let pick = |frames: Vec<(String, ServerMsg)>, want: &dyn Fn(&ServerMsg) -> bool| {
                stamp(
                    frames
                        .into_iter()
                        .map(|(_, m)| m)
                        .find(|m| want(m))
                        .expect("the frame is in the projection"),
                )
            };
            let is_stall = |m: &ServerMsg| matches!(m, ServerMsg::SessionApprovalStall { .. });
            let is_question = |m: &ServerMsg| matches!(m, ServerMsg::SessionQuestionState { .. });
            let is_gate = |m: &ServerMsg| matches!(m, ServerMsg::SessionDeviceGate { .. });

            // A force push waits on the Mac; a later one was approved, another denied.
            let held = [held_bash(WAITING_REQUEST, "git push --force origin main")];
            let waiting = pick(
                project(&ViewInput {
                    tag: TAG,
                    turns: &[],
                    held: &held,
                    endings: &[],
                    gate_open: true,
                    host_name: HOST,
                    cards: None,
                }),
                &is_stall,
            );
            let approved = pick(
                project(&ViewInput {
                    tag: TAG,
                    turns: &[],
                    held: &[],
                    endings: &[ended(
                        "a0b1c2d3-e4f5-4a6b-8c7d-9e0f1a2b3c4d",
                        "allowed_once",
                    )],
                    gate_open: true,
                    host_name: HOST,
                    cards: None,
                }),
                &is_stall,
            );
            let denied = pick(
                project(&ViewInput {
                    tag: TAG,
                    turns: &[],
                    held: &[],
                    endings: &[ended("b1c2d3e4-f5a6-4b7c-9d8e-0f1a2b3c4d5e", "denied")],
                    gate_open: true,
                    host_name: HOST,
                    cards: None,
                }),
                &is_stall,
            );

            // The question: held (answerable), then answered from the phone.
            let asked = [wire(
                "c2d3e4f5-a6b7-4c8d-8e9f-1a2b3c4d5e6f",
                ANSWER_TOOL_USE_ID,
                "AskUserQuestion",
                question_input(),
            )];
            let open = pick(
                project(&ViewInput {
                    tag: TAG,
                    turns: &turns,
                    held: &asked,
                    endings: &[],
                    gate_open: true,
                    host_name: HOST,
                    cards: None,
                }),
                &is_question,
            );
            let answered_by_phone = EndingSummary {
                request_id: "c2d3e4f5-a6b7-4c8d-8e9f-1a2b3c4d5e6f".into(),
                tool_use_id: Some(ANSWER_TOOL_USE_ID.into()),
                tool_name: "AskUserQuestion".into(),
                question: true,
                tool: "AskUserQuestion".into(),
                target: String::new(),
                outcome: "answered".into(),
                by: Some(PHONE_NAME.into()),
                choice: Some(ANSWER_LABEL.into()),
            };
            let answered = pick(
                project(&ViewInput {
                    tag: TAG,
                    turns: &turns,
                    held: &[],
                    endings: &[answered_by_phone],
                    gate_open: true,
                    host_name: HOST,
                    cards: None,
                }),
                &is_question,
            );

            // The Mac has switched device messages off for this focus.
            let closed = pick(
                project(&ViewInput {
                    tag: TAG,
                    turns: &[],
                    held: &[],
                    endings: &[],
                    gate_open: false,
                    host_name: HOST,
                    cards: None,
                }),
                &is_gate,
            );

            assert!(
                matches!(&open, ServerMsg::SessionQuestionState { host: Some(h), state: nostromo::ipc::protocol::QuestionState::Open { answerable: true }, .. } if h == HOST),
                "{open:?}"
            );
            assert!(
                matches!(&answered, ServerMsg::SessionQuestionState { state: nostromo::ipc::protocol::QuestionState::Answered { by, choice: Some(c) }, .. }
                    if by == PHONE_NAME && c == ANSWER_LABEL),
                "{answered:?}"
            );
            assert!(
                matches!(&closed, ServerMsg::SessionDeviceGate { open: false, host: Some(h), .. } if h == HOST),
                "{closed:?}"
            );
            for (m, want) in [
                (&waiting, nostromo::ipc::protocol::StallState::Waiting),
                (&approved, nostromo::ipc::protocol::StallState::Approved),
                (&denied, nostromo::ipc::protocol::StallState::Denied),
            ] {
                assert!(
                    matches!(m, ServerMsg::SessionApprovalStall { state, host: Some(h), .. } if *state == want && h == HOST),
                    "{m:?}"
                );
            }
            // The stall's id is made from the request id, which is never sent.
            let ServerMsg::SessionApprovalStall { stall_id: id, .. } = &waiting else {
                unreachable!()
            };
            assert_eq!(*id, stall_id(WAITING_REQUEST));
            assert!(!rendered(&waiting).contains(WAITING_REQUEST));

            vec![
                ("session_question_state.open.json", open),
                ("session_question_state.answered.json", answered),
                ("session_approval_stall.waiting.json", waiting),
                ("session_approval_stall.approved.json", approved),
                ("session_approval_stall.denied.json", denied),
                ("session_device_gate.closed.json", closed),
            ]
        }

        /// The signature verifies with the daemon's own check for host `studio`, the
        /// canonical bytes are the contract's, and the rest matches what is built here.
        pub fn check_signed_answer(fresh: &ClientMsg) {
            let name = "device_act_answer.json";
            if updating() {
                return check(name, fresh);
            }
            let committed: ClientMsg = serde_json::from_str(&read(name)).expect("decodes");
            let key = PublicKey::parse(&Key::fixed(KEY_A_PKCS8).public_b64()).unwrap();
            let action = Action::of(&committed).expect("a signed action");
            assert!(
                action.verify(&key, DEVICE, HOST),
                "{name}: its signature does not verify for {HOST} with the test key"
            );
            assert!(
                !action.verify(&key, DEVICE, "kobe"),
                "{name}: a signature for {HOST} must not verify for another host"
            );
            // The body the signature covers, from the contract, written without the daemon.
            assert_eq!(
                action.body().as_ref(),
                answer_body().as_bytes(),
                "{name}: the body is tool_use_id, turn_id, block, option, label, one per line"
            );
            assert_eq!(
                String::from_utf8(signed_bytes(&action, DEVICE, HOST).unwrap()).unwrap(),
                canonical("answer", &action.proof.action_id, answer_body().as_bytes())
            );
            let unsigned = |m: &ClientMsg| -> String {
                let mut v = serde_json::to_value(m).unwrap();
                v["proof"]["sig"] = json!(SIGNATURE_PLACEHOLDER);
                rendered(&v)
            };
            assert_eq!(unsigned(&committed), unsigned(fresh), "{name}");
        }
    }
}

#[tokio::test]
async fn slice_2_frames_match_their_committed_golden_files() {
    for (name, msg) in slice2::signed_envelopes() {
        slice2::check_signed(name, &msg);
    }
    slice2::check_key_file();
    slice2::check("device_act_status.json", &slice2::status_msg());
    let mut server = slice2::results();
    server.extend(slice2::transcript());
    let f = fixtures().await;
    for (from, to) in [
        (
            "frame-device-act-state-act.json",
            "device_act_state.act.json",
        ),
        ("frame-device-act-offer.json", "device_act_offer.json"),
    ] {
        let m = f
            .server
            .iter()
            .find(|(n, _)| *n == from)
            .unwrap_or_else(|| panic!("no {from}"))
            .1
            .clone();
        server.push((to, m));
    }
    for (name, msg) in &server {
        slice2::check(name, msg);
    }
    // Every file decodes as the daemon's own message and re-encodes identically.
    for (name, _) in &server {
        let text = std::fs::read_to_string(slice2::dir().join(name)).unwrap();
        let back: ServerMsg = serde_json::from_str(&text).expect(name);
        assert_eq!(rendered(&back), text, "{name}");
    }
    for name in [
        "device_act_send.json",
        "device_act_stop.json",
        "device_act_status.json",
    ] {
        let text = std::fs::read_to_string(slice2::dir().join(name)).unwrap();
        let back: ClientMsg = serde_json::from_str(&text).expect(name);
        assert_eq!(rendered(&back), text, "{name}");
    }
    // Exactly these files.
    let mut have: Vec<String> = std::fs::read_dir(slice2::dir())
        .expect("fixture directory")
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    // The slice 3 files are listed and checked by their own test.
    have.retain(|n| !slice2::slice3::NAMES.contains(&n.as_str()));
    have.sort();
    assert_eq!(have, slice2::names(&server), "a stale or unlisted fixture");
}

#[test]
fn the_unicode_goldens_are_the_daemons_signed_bytes_for_text_exactly_as_written() {
    let k = slice2::public_key_file();
    let nfd = k["send_canonical_nfd"].as_str().unwrap();
    let nfc = k["send_canonical_nfc"].as_str().unwrap();
    assert_ne!(nfd, nfc, "decomposed and composed text are different bytes");
    for (text, canon) in [(slice2::TEXT_NFD, nfd), (slice2::TEXT_NFC, nfc)] {
        let msg = ClientMsg::DeviceActSend {
            host: slice2::HOST.into(),
            tag: "cody-1".into(),
            text: text.into(),
            proof: nostromo::ipc::act::ActProof {
                action_id: "6f1b0f6e-6f0c-4a39-8d55-0c4b1f0a9a11".into(),
                created_at_ms: 1_795_000_000_000,
                sig: String::new(),
            },
            images: vec![],
        };
        let action = nostromo::ipc::act::rules::Action::of(&msg).expect("a signed action");
        assert_eq!(
            String::from_utf8(
                nostromo::ipc::act::rules::signed_bytes(&action, slice2::DEVICE, slice2::HOST)
                    .unwrap()
            )
            .unwrap(),
            canon
        );
    }
}

#[test]
fn the_send_fixture_names_its_device_and_host_in_the_signed_bytes() {
    let k = slice2::public_key_file();
    let canon = k["send_canonical"].as_str().unwrap();
    assert!(canon.starts_with("nostromo-act/1\nsend\n"));
    assert!(canon.contains(&format!("\n{}\n{}\n", slice2::DEVICE, slice2::HOST)));
}

#[test]
fn the_lost_and_file_mention_goldens_carry_the_reasons_the_phone_shows_words_for() {
    for (name, state, reason) in [
        ("device_act_result.lost.json", "lost", "may_have_reached"),
        (
            "device_act_result.refused.file_mention.json",
            "refused",
            "file_mention",
        ),
    ] {
        let text = std::fs::read_to_string(slice2::dir().join(name))
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        let v: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(v["type"], "device_act_result", "{name}");
        assert_eq!(v["state"], state, "{name}");
        assert_eq!(v["reason"], reason, "{name}");
        assert_eq!(v["host"], slice2::HOST, "{name}");
    }
}

#[test]
fn slice_3_frames_match_their_committed_golden_files() {
    slice2::slice3::check_signed_answer(&slice2::slice3::signed_envelope());
    let mut server = slice2::slice3::results();
    server.extend(slice2::slice3::attach_frames());
    for (name, msg) in &server {
        slice2::check(name, msg);
    }
    // Every file decodes as the daemon's own message and re-encodes identically.
    for (name, _) in &server {
        let text = std::fs::read_to_string(slice2::dir().join(name)).unwrap();
        let back: ServerMsg = serde_json::from_str(&text).expect(name);
        assert_eq!(rendered(&back), text, "{name}");
    }
    let text = std::fs::read_to_string(slice2::dir().join("device_act_answer.json")).unwrap();
    let back: ClientMsg = serde_json::from_str(&text).expect("device_act_answer.json");
    assert_eq!(rendered(&back), text);
    // Exactly the files this slice owns are named; none is missing.
    let mut owned: Vec<String> = server.iter().map(|(n, _)| n.to_string()).collect();
    owned.push("device_act_answer.json".to_string());
    owned.sort();
    let mut named: Vec<String> = slice2::slice3::NAMES
        .iter()
        .map(|s| s.to_string())
        .collect();
    named.sort();
    assert_eq!(owned, named);
}

#[test]
fn the_answer_fixture_names_its_question_and_its_canonical_bytes_are_written_out() {
    let k = slice2::public_key_file();
    let canon = k["answer_canonical"].as_str().unwrap();
    assert!(canon.starts_with("nostromo-act/1\nanswer\n"), "{canon}");
    assert!(canon.contains(&format!("\n{}\n{}\n", slice2::DEVICE, slice2::HOST)));
    assert_eq!(
        slice2::slice3::answer_body(),
        "toolu_01AskDb\nt7\n1\n1\nSQLite",
        "tool_use_id, turn_id, block_index, option_index, option_label, one per line"
    );
}

#[test]
fn the_slice_3_goldens_carry_the_states_and_never_a_request_id() {
    let read = |name: &str| -> Value {
        serde_json::from_str(
            &std::fs::read_to_string(slice2::dir().join(name))
                .unwrap_or_else(|e| panic!("{name}: {e}")),
        )
        .unwrap()
    };
    let answered = read("device_act_result.answered.json");
    assert_eq!(
        (
            answered["state"].as_str(),
            answered["by"].as_str(),
            answered["choice"].as_str()
        ),
        (Some("answered"), Some("Ada's iPhone"), Some("SQLite"))
    );
    let elsewhere = read("device_act_result.answered_elsewhere.json");
    assert_eq!(
        (
            elsewhere["state"].as_str(),
            elsewhere["by"].as_str(),
            elsewhere["choice"].as_str()
        ),
        (
            Some("answered_elsewhere"),
            Some(slice2::HOST),
            Some("Postgres")
        )
    );
    let open = read("session_question_state.open.json");
    assert_eq!(open["state"], json!({"kind": "open", "answerable": true}));
    let done = read("session_question_state.answered.json");
    assert_eq!(
        done["state"],
        json!({"kind": "answered", "by": "Ada's iPhone", "choice": "SQLite"})
    );
    for (name, state) in [
        ("session_approval_stall.waiting.json", "waiting"),
        ("session_approval_stall.approved.json", "approved"),
        ("session_approval_stall.denied.json", "denied"),
    ] {
        let v = read(name);
        assert_eq!(v["type"], "session_approval_stall", "{name}");
        assert_eq!(v["state"], state, "{name}");
        assert_eq!(
            (v["tool"].as_str(), v["target"].as_str()),
            (Some("Bash"), Some("git")),
            "{name}"
        );
        assert_eq!(v["stall_id"].as_str().map(str::len), Some(16), "{name}");
    }
    let waiting = read("session_approval_stall.waiting.json");
    assert_eq!(
        waiting["stall_id"].as_str().unwrap(),
        &URL_SAFE_NO_PAD.encode(Sha256::digest(slice2::slice3::WAITING_REQUEST.as_bytes()))[..16],
        "first 16 base64url characters of SHA-256(request id)"
    );
    assert!(!waiting
        .to_string()
        .contains(slice2::slice3::WAITING_REQUEST));
    assert_eq!(read("session_device_gate.closed.json")["open"], false);
}

// ── the Device activity vocabulary ───────────────────────────────────────────

/// Every result (`ActState`) and every reason (`ActRefusal`) a Device activity line can carry, as the
/// daemon writes them. The Mac app's Device activity view reads this file and fails if it has no words
/// for one of them, so a new reason cannot reach the screen as a wrong sentence.
///
/// The two `match`es are exhaustive on purpose: a new variant does not compile until it is listed here,
/// and listing it changes the committed file (regenerate with UPDATE_GOLDEN=1).
#[test]
fn the_device_activity_vocabulary_matches_the_committed_file() {
    use nostromo::ipc::act::{ActRefusal, ActState};

    fn state_name(s: ActState) -> &'static str {
        match s {
            ActState::Received => "received",
            ActState::Queued => "queued",
            ActState::Delivered => "delivered",
            ActState::TakenBack => "taken_back",
            ActState::Stopped => "stopped",
            ActState::NotRunning => "not_running",
            ActState::Refused => "refused",
            ActState::Answered => "answered",
            ActState::AnsweredElsewhere => "answered_elsewhere",
            ActState::Lost => "lost",
            ActState::RunStarted => "run_started",
            ActState::RunInProgress => "run_in_progress",
            ActState::SessionStarted => "session_started",
            ActState::Unknown => "unknown",
        }
    }
    let states = [
        ActState::Received,
        ActState::Queued,
        ActState::Delivered,
        ActState::TakenBack,
        ActState::Stopped,
        ActState::NotRunning,
        ActState::Refused,
        ActState::Answered,
        ActState::AnsweredElsewhere,
        ActState::Lost,
        ActState::RunStarted,
        ActState::RunInProgress,
        ActState::Unknown,
        ActState::SessionStarted,
    ];
    let refusals = [
        ActRefusal::NotAct,
        ActRefusal::Revoked,
        ActRefusal::NotAccepted,
        ActRefusal::BadProof,
        ActRefusal::Expired,
        ActRefusal::ClockSkew,
        ActRefusal::RateLimited,
        ActRefusal::HostUnreachable,
        ActRefusal::EgressMetadata,
        ActRefusal::FocusClosed,
        ActRefusal::NotAnswerable,
        ActRefusal::TooLong,
        ActRefusal::SlashCommand,
        ActRefusal::FileMention,
        ActRefusal::StoppedOnHost,
        ActRefusal::SessionEnded,
        ActRefusal::MayHaveReached,
        ActRefusal::Malformed,
        ActRefusal::ApprovalsOff,
        ActRefusal::DecisionsOff,
        ActRefusal::RequestChanged,
        ActRefusal::TimedOut,
        ActRefusal::DenyOnly,
        ActRefusal::NotPending,
        ActRefusal::TooManyImages,
        ActRefusal::ImageTooLarge,
        ActRefusal::ImageUnreadable,
        ActRefusal::PerriOff,
        ActRefusal::NotFound,
        ActRefusal::NoEffectOnChecks,
        ActRefusal::PerriUnavailable,
        ActRefusal::DecisionChanged,
        ActRefusal::DecisionStale,
        ActRefusal::NotOpen,
        ActRefusal::AutoUnavailable,
        ActRefusal::ScopeChanged,
        ActRefusal::NotConfiguredAtMac,
        ActRefusal::KindNotAllowed,
        ActRefusal::SessionsOff,
        ActRefusal::ChoicesChanged,
        ActRefusal::StartFailed,
        ActRefusal::Unknown,
    ];
    // The names the daemon writes are serde's, not the ones above: check they agree.
    for s in states {
        assert_eq!(serde_json::to_value(s).unwrap(), json!(state_name(s)));
    }
    for r in refusals {
        assert_eq!(serde_json::to_value(r).unwrap(), json!(r.as_str()));
    }
    let kinds: Vec<serde_json::Value> = [
        nostromo::ipc::act::ActivityKind::SentMessage,
        nostromo::ipc::act::ActivityKind::StoppedTurn,
        nostromo::ipc::act::ActivityKind::AnsweredQuestion,
        nostromo::ipc::act::ActivityKind::ApprovedRequest,
        nostromo::ipc::act::ActivityKind::DeniedRequest,
        nostromo::ipc::act::ActivityKind::AnsweredDecision,
        nostromo::ipc::act::ActivityKind::RefusedAction,
        nostromo::ipc::act::ActivityKind::Status,
        nostromo::ipc::act::ActivityKind::AddedWatch,
        nostromo::ipc::act::ActivityKind::ChangedReviewQueue,
        nostromo::ipc::act::ActivityKind::StartedReview,
        nostromo::ipc::act::ActivityKind::ApprovedPr,
        nostromo::ipc::act::ActivityKind::RequestedChanges,
        nostromo::ipc::act::ActivityKind::LeftReview,
        nostromo::ipc::act::ActivityKind::AutoModeOn,
        nostromo::ipc::act::ActivityKind::AutoModeReconfirmed,
        nostromo::ipc::act::ActivityKind::AutoModeOff,
        nostromo::ipc::act::ActivityKind::AutoModeTripped,
        nostromo::ipc::act::ActivityKind::AutoModeLapsed,
        nostromo::ipc::act::ActivityKind::AutoPosted,
        nostromo::ipc::act::ActivityKind::AutoSkippedOwnPr,
        nostromo::ipc::act::ActivityKind::StartedSession,
    ]
    .iter()
    .map(|k| serde_json::to_value(k).unwrap())
    .collect();
    check(
        "activity-vocabulary.json",
        &json!({
            "results": states.iter().map(|s| state_name(*s)).collect::<Vec<_>>(),
            "reasons": refusals.iter().map(|r| r.as_str()).collect::<Vec<_>>(),
            "kinds": kinds,
        }),
    );
}

// ── pictures from a paired Act device (`docs/device-act-images.md`) ──────────
//
// `tests/fixtures/act/*images*`, `*text-only*`, `server-turn-image-count.json`:
// the send with pictures one frame per source, the exact bytes its signature
// covers (made by the daemon's own `Action`, `images::check` and
// `signed_bytes`, checked against the contract written out here), a text-only
// send exactly as before pictures, the gate frame with the limits (from the
// real `attach_view::project`), a refusal per new code, and a turn that
// answers two pictures (from the real transcript parser). Regenerate with
// `UPDATE_GOLDEN=1` as above.

mod images_golden {
    use super::*;
    use nostromo::ipc::act::attach_view::{project, ViewInput};
    use nostromo::ipc::act::images::{self, DeviceActImage, ImageLimitsWire};
    use nostromo::ipc::act::proof::PublicKey;
    use nostromo::ipc::act::rules::{signed_bytes, Action};
    use nostromo::ipc::act::{ActProof, ActRefusal, ActState};
    use nostromo::ipc::stream_json::{SessionTranscript, TurnDelta};

    pub const NAMES: &[&str] = &[
        "client-device-act-send-images.json",
        "send-images-signed-bytes.json",
        "client-device-act-send-text-only.json",
        "server-session-device-gate-images.json",
        "server-device-act-result-image-refusals.json",
        "server-turn-image-count.json",
    ];

    const HOST: &str = "kobe";
    const TAG: &str = "cody-1";
    const DEVICE: &str = "dev-golden";
    const CREATED: u64 = 1_733_400_001_000;
    const IDS: [&str; 3] = [
        "3b1f6c2a-9d4e-4f5a-8b6c-7d8e9f0a1b2c",
        "4c2a7d3b-0e5f-4a6b-9c7d-8e9f0a1b2c3d",
        "5d3b8e4c-1f6a-4b7c-8d8e-9f0a1b2c3d4e",
    ];

    fn crc32(data: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for &b in data {
            crc ^= u32::from(b);
            for _ in 0..8 {
                crc = if crc & 1 != 0 {
                    (crc >> 1) ^ 0xEDB8_8320
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }

    fn chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut v = (data.len() as u32).to_be_bytes().to_vec();
        v.extend_from_slice(kind);
        v.extend_from_slice(data);
        let mut covered = kind.to_vec();
        covered.extend_from_slice(data);
        v.extend_from_slice(&crc32(&covered).to_be_bytes());
        v
    }

    /// A real 1 x 1 black PNG (stored zlib IDAT).
    pub fn png_1x1() -> Vec<u8> {
        let mut v = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        v.extend(chunk(b"IHDR", &[0, 0, 0, 1, 0, 0, 0, 1, 8, 2, 0, 0, 0]));
        let raw = [0u8, 0, 0, 0];
        let (mut a, mut b) = (1u32, 0u32);
        for &x in &raw {
            a = (a + u32::from(x)) % 65_521;
            b = (b + a) % 65_521;
        }
        let mut z = vec![0x78, 0x01, 0x01, 0x04, 0x00, 0xFB, 0xFF];
        z.extend_from_slice(&raw);
        z.extend_from_slice(&((b << 16) | a).to_be_bytes());
        v.extend(chunk(b"IDAT", &z));
        v.extend(chunk(b"IEND", &[]));
        v
    }

    /// A baseline JPEG header of 4 x 2: SOI, APP0, SOF0, SOS, EOI.
    pub fn jpeg_4x2() -> Vec<u8> {
        let mut v = vec![0xFF, 0xD8];
        v.extend_from_slice(&[
            0xFF, 0xE0, 0x00, 0x10, b'J', b'F', b'I', b'F', 0x00, 0x01, 0x01, 0x00, 0x00, 0x01,
            0x00, 0x01, 0x00, 0x00,
        ]);
        v.extend_from_slice(&[
            0xFF, 0xC0, 0x00, 0x11, 0x08, 0x00, 0x02, 0x00, 0x04, 0x03, 0x01, 0x22, 0x00, 0x02,
            0x11, 0x01, 0x03, 0x11, 0x01,
        ]);
        v.extend_from_slice(&[
            0xFF, 0xDA, 0x00, 0x0C, 0x03, 0x01, 0x00, 0x02, 0x11, 0x03, 0x11, 0x00, 0x3F, 0x00,
            0x12, 0x34, 0xFF, 0xD9,
        ]);
        v
    }

    fn image(media_type: &str, source: &str, bytes: &[u8]) -> DeviceActImage {
        serde_json::from_value(json!({
            "media_type": media_type, "source": source, "data": STANDARD.encode(bytes),
        }))
        .unwrap()
    }

    fn send(id: &str, text: &str, images: Vec<DeviceActImage>, sig: &str) -> ClientMsg {
        ClientMsg::DeviceActSend {
            host: HOST.into(),
            tag: TAG.into(),
            text: text.into(),
            images,
            proof: ActProof {
                action_id: id.into(),
                created_at_ms: CREATED,
                sig: sig.into(),
            },
        }
    }

    /// One frame per source, keyed by it.
    fn by_source() -> Value {
        json!({
            "app_screen": send(IDS[0], "Why is this card empty?",
                vec![image("image/png", "app_screen", &png_1x1())], SIGNATURE_PLACEHOLDER),
            "photo": send(IDS[1], "(image attached)",
                vec![image("image/jpeg", "photo", &jpeg_4x2())], SIGNATURE_PLACEHOLDER),
            "pasted": send(IDS[2], "Same as this one",
                vec![image("image/png", "pasted", &png_1x1())], SIGNATURE_PLACEHOLDER),
        })
    }

    /// The signed bytes of a two-picture send, made by the daemon's own code.
    fn signed_bytes_file() -> Value {
        let text = "Compare these two";
        let (a, b) = (png_1x1(), jpeg_4x2());
        let msg = send(
            IDS[0],
            text,
            vec![
                image("image/png", "app_screen", &a),
                image("image/jpeg", "photo", &b),
            ],
            "",
        );
        let action = Action::of(&msg).unwrap();
        let checked = images::check(action.images).expect("real pictures");
        let action = action.with_checked(&checked);
        let body = action.body().into_owned();
        let bytes = signed_bytes(&action, DEVICE, HOST).unwrap();

        // The contract, written out independently.
        let digest = |x: &[u8]| URL_SAFE_NO_PAD.encode(Sha256::digest(x));
        let want_body = format!(
            "nostromo-act-send-images/1\n2\nimage/png\tapp_screen\t{}\t{}\nimage/jpeg\tphoto\t{}\t{}\n{text}",
            a.len(),
            digest(&a),
            b.len(),
            digest(&b)
        );
        assert_eq!(body, want_body.as_bytes());
        let want_bytes = format!(
            "nostromo-act/1\nsend_images\n{DEVICE}\n{HOST}\n{TAG}\n{}\n{CREATED}\n{}",
            IDS[0],
            digest(want_body.as_bytes())
        );
        assert_eq!(bytes, want_bytes.as_bytes());

        // A signature by fixed key A over those bytes verifies with the
        // daemon's own check (a fresh signature differs every time, so the file
        // holds the bytes, not one).
        let key = Key::fixed(KEY_A_PKCS8);
        let sig = URL_SAFE_NO_PAD.encode(key.pair.sign(&key.rng, &bytes).unwrap().as_ref());
        let signed = send(
            IDS[0],
            text,
            vec![
                image("image/png", "app_screen", &a),
                image("image/jpeg", "photo", &b),
            ],
            &sig,
        );
        let signed_action = Action::of(&signed).unwrap();
        let public = PublicKey::from_bytes(&key.public_bytes()).unwrap();
        assert!(signed_action
            .with_checked(&checked)
            .verify(&public, DEVICE, HOST));

        json!({
            "kind": "send_images", "device_id": DEVICE, "host": HOST, "tag": TAG,
            "action_id": IDS[0], "created_at_ms": CREATED, "text": text,
            "images": [
                {"media_type": "image/png", "source": "app_screen", "data": STANDARD.encode(&a)},
                {"media_type": "image/jpeg", "source": "photo", "data": STANDARD.encode(&b)},
            ],
            "body_b64": URL_SAFE_NO_PAD.encode(&body),
            "body_sha256": digest(&body),
            "bytes_b64": URL_SAFE_NO_PAD.encode(&bytes),
        })
    }

    fn text_only() -> ClientMsg {
        send(
            IDS[1],
            "Run the tests again, please.",
            vec![],
            SIGNATURE_PLACEHOLDER,
        )
    }

    fn gate() -> ServerMsg {
        let frames = project(&ViewInput {
            tag: TAG,
            turns: &[],
            held: &[],
            endings: &[],
            gate_open: true,
            host_name: HOST,
            cards: None,
        });
        let (_, gate) = frames.into_iter().find(|(k, _)| k == "gate").unwrap();
        // The satellite's forwarder stamps its own name on a routed frame.
        match gate {
            ServerMsg::SessionDeviceGate {
                tag,
                open,
                approvals,
                images,
                ..
            } => ServerMsg::SessionDeviceGate {
                tag,
                host: Some(HOST.into()),
                open,
                approvals,
                images,
            },
            other => panic!("{other:?}"),
        }
    }

    fn refusals() -> Value {
        let result = |reason| ServerMsg::DeviceActResult {
            action_id: IDS[0].into(),
            host: HOST.into(),
            state: ActState::Refused,
            reason: Some(reason),
            at_ms: 1_733_400_002_000,
            server_time_ms: 1_733_400_002_050,
            by: None,
            choice: None,
            revision: None,
            run_id: None,
            tag: None,
        };
        json!({
            "too_many_images": result(ActRefusal::TooManyImages),
            "image_too_large": result(ActRefusal::ImageTooLarge),
            "image_unreadable": result(ActRefusal::ImageUnreadable),
        })
    }

    /// A live echo of a message with two pictures, through the real parser.
    fn turn_frame() -> ServerMsg {
        let mut t = SessionTranscript::new();
        t.set_live(true);
        let line = json!({"type": "user", "isReplay": true,
        "timestamp": "2026-12-08T16:00:00.000Z",
        "message": {"role": "user", "content": [
            {"type": "text", "text": "Compare these two"},
            {"type": "image", "source": {"type": "base64", "media_type": "image/png",
                "data": STANDARD.encode(png_1x1())}},
            {"type": "image", "source": {"type": "base64", "media_type": "image/jpeg",
                "data": STANDARD.encode(jpeg_4x2())}},
        ]}});
        let delta = t
            .ingest_line(&line.to_string())
            .into_iter()
            .find(|d| matches!(d, TurnDelta::TurnStarted { .. }))
            .expect("the echo starts a turn");
        ServerMsg::SessionTurnDelta {
            tag: TAG.into(),
            delta,
            host: Some(HOST.into()),
        }
    }

    #[test]
    fn the_picture_frames_match_their_committed_golden_files() {
        check(NAMES[0], &by_source());
        check(NAMES[1], &signed_bytes_file());
        check(NAMES[2], &text_only());
        check(NAMES[3], &gate());
        check(NAMES[4], &refusals());
        check(NAMES[5], &turn_frame());
    }

    #[test]
    fn the_picture_goldens_decode_as_the_daemons_own_messages() {
        let sends: std::collections::BTreeMap<String, ClientMsg> =
            serde_json::from_str(&read(NAMES[0])).unwrap();
        assert_eq!(sends.len(), 3);
        for (source, msg) in &sends {
            match msg {
                ClientMsg::DeviceActSend { images, .. } => {
                    assert_eq!(images.len(), 1);
                    assert_eq!(images[0].source.as_str(), source);
                    assert!(images::check(images).is_ok(), "{source}: real pictures");
                }
                other => panic!("{other:?}"),
            }
        }
        let text_only: ClientMsg = serde_json::from_str(&read(NAMES[2])).unwrap();
        assert_eq!(rendered(&text_only), read(NAMES[2]));
        let gate: ServerMsg = serde_json::from_str(&read(NAMES[3])).unwrap();
        assert!(matches!(
            gate,
            ServerMsg::SessionDeviceGate { images: Some(l), .. } if l == ImageLimitsWire::current()
        ));
        let results: std::collections::BTreeMap<String, ServerMsg> =
            serde_json::from_str(&read(NAMES[4])).unwrap();
        for (code, msg) in &results {
            match msg {
                ServerMsg::DeviceActResult {
                    reason: Some(r), ..
                } => assert_eq!(r.as_str(), code),
                other => panic!("{other:?}"),
            }
        }
        let turn: ServerMsg = serde_json::from_str(&read(NAMES[5])).unwrap();
        match turn {
            ServerMsg::SessionTurnDelta {
                delta: TurnDelta::TurnStarted { turn },
                ..
            } => {
                assert_eq!(turn.image_count, 2);
                assert_eq!(turn.user_input, "Compare these two");
            }
            other => panic!("{other:?}"),
        }
        // A count only: no picture's bytes in the turn file.
        assert!(!read(NAMES[5]).contains(&STANDARD.encode(png_1x1())));
    }

    /// A text-only send is byte for byte what it was before pictures: no
    /// `images` key at all.
    #[test]
    fn a_text_only_send_has_exactly_the_shape_it_had_before_pictures() {
        let before = format!(
            r#"{{"type":"device_act_send","host":"{HOST}","tag":"{TAG}","text":"Run the tests again, please.","proof":{{"action_id":"{}","created_at_ms":{CREATED},"sig":"{SIGNATURE_PLACEHOLDER}"}}}}"#,
            IDS[1]
        );
        assert_eq!(serde_json::to_string(&text_only()).unwrap(), before);
        // And it decodes as a send with no pictures, signed as `send`.
        let back: ClientMsg = serde_json::from_str(&before).unwrap();
        assert_eq!(Action::of(&back).unwrap().signed_kind(), "send");
    }
}

// ── the Perri queue verb (`perri_queue`, Q2c) ─────────────────────────────────
//
// `docs/device-approvals.md`, "`perri_queue`". A request frame per verb, the
// signed bytes the contract names (kind `perri_queue`, tag `perri`, signed with
// fixed key A and checked with the daemon's own verification), and the results
// a device is told, `answered` carrying the queue's `revision`. The Mac and Kit
// decode these in their Swift tests. Regenerate with `UPDATE_GOLDEN=1` as above.

mod perri_queue_golden {
    use super::*;
    use nostromo::ipc::act::proof::PublicKey;
    use nostromo::ipc::act::rules::{signed_bytes, Action};
    use nostromo::ipc::act::{ActProof, ActRefusal, ActState};
    use nostromo::ipc::protocol::PerriQueueVerb;

    pub const NAMES: &[&str] = &[
        "client-device-act-perri-queue.json",
        "perri-queue-signed-bytes.json",
        "server-device-act-result-perri-queue.json",
    ];

    const HOST: &str = "studio";
    const DEVICE: &str = "dev-golden";
    const CREATED: u64 = 1_733_400_001_000;
    const ACTION_ID: &str = "6f1c2a3e-8b4d-4e5f-9a6b-7c8d9e0f1a2b";

    fn proof(sig: &str) -> ActProof {
        ActProof {
            action_id: ACTION_ID.into(),
            created_at_ms: CREATED,
            sig: sig.into(),
        }
    }

    /// One frame per verb: every argument given, the defaults, and none.
    fn frame(case: &str, sig: &str) -> ClientMsg {
        let (op, reason, deferred_to, until, resurface, head) = match case {
            "defer" => (
                PerriQueueVerb::Defer,
                Some("waiting on the schema review"),
                Some("dave"),
                Some("2026-12-22"),
                Some(false),
                None,
            ),
            "ignore" => (
                PerriQueueVerb::Ignore,
                Some("not mine to review"),
                None,
                None,
                None,
                Some(false),
            ),
            "hold" => (
                PerriQueueVerb::Hold,
                Some("parked until the schema lands"),
                None,
                None,
                None,
                None,
            ),
            "unhide" => (PerriQueueVerb::Unhide, None, None, None, None, None),
            other => panic!("{other}"),
        };
        ClientMsg::DeviceActPerriQueue {
            host: HOST.into(),
            op,
            repo: "example-org/app".into(),
            number: 102,
            reason: reason.map(str::to_owned),
            deferred_to: deferred_to.map(str::to_owned),
            until: until.map(str::to_owned),
            resurface_on_new_head: resurface,
            until_head_changes: head,
            proof: proof(sig),
        }
    }

    const CASES: [&str; 4] = ["defer", "ignore", "hold", "unhide"];

    fn requests() -> Value {
        let mut out = serde_json::Map::new();
        for case in CASES {
            out.insert(
                case.to_string(),
                serde_json::to_value(frame(case, SIGNATURE_PLACEHOLDER)).unwrap(),
            );
        }
        Value::Object(out)
    }

    /// The signed body of each case, written out here from the contract:
    /// `{op}\n{repo}\n{number}\n{until or -}\n{flags}\n{b64url sha256(reason)}\n{b64url sha256(deferred_to)}`.
    fn contract_body(case: &str) -> String {
        let digest = |t: &str| URL_SAFE_NO_PAD.encode(Sha256::digest(t.as_bytes()));
        match case {
            // resurface_on_new_head off, until_head_changes absent (its default, 1).
            "defer" => format!(
                "defer\nexample-org/app\n102\n2026-12-22\n01\n{}\n{}",
                digest("waiting on the schema review"),
                digest("dave")
            ),
            // resurface_on_new_head absent (1), until_head_changes off.
            "ignore" => format!(
                "ignore\nexample-org/app\n102\n-\n10\n{}\n{}",
                digest("not mine to review"),
                digest("")
            ),
            "hold" => format!(
                "hold\nexample-org/app\n102\n-\n11\n{}\n{}",
                digest("parked until the schema lands"),
                digest("")
            ),
            "unhide" => format!(
                "unhide\nexample-org/app\n102\n-\n11\n{}\n{}",
                digest(""),
                digest("")
            ),
            other => panic!("{other}"),
        }
    }

    fn signed_bytes_file() -> Value {
        let digest = |x: &[u8]| URL_SAFE_NO_PAD.encode(Sha256::digest(x));
        let key = Key::fixed(KEY_A_PKCS8);
        let public = PublicKey::from_bytes(&key.public_bytes()).unwrap();
        let mut cases = serde_json::Map::new();
        for case in CASES {
            let want_body = contract_body(case);
            let msg = frame(case, "");
            let action = Action::of(&msg).unwrap();
            assert_eq!(action.body().into_owned(), want_body.as_bytes(), "{case}");

            // The envelope, written out independently.
            let want_bytes = format!(
                "nostromo-act/1\nperri_queue\n{DEVICE}\n{HOST}\nperri\n{ACTION_ID}\n{CREATED}\n{}",
                digest(want_body.as_bytes())
            );
            let bytes = signed_bytes(&action, DEVICE, HOST).unwrap();
            assert_eq!(bytes, want_bytes.as_bytes(), "{case}");

            // A signature by fixed key A over those bytes verifies with the
            // daemon's own check (a fresh signature differs every time, so the
            // file holds the bytes, not one).
            let sig = URL_SAFE_NO_PAD.encode(key.pair.sign(&key.rng, &bytes).unwrap().as_ref());
            let signed = frame(case, &sig);
            assert!(
                Action::of(&signed).unwrap().verify(&public, DEVICE, HOST),
                "{case}"
            );
            // And not for another host, device or body.
            assert!(!Action::of(&signed)
                .unwrap()
                .verify(&public, DEVICE, "elsewhere"));
            assert!(!Action::of(&signed)
                .unwrap()
                .verify(&public, "dev-other", HOST));

            cases.insert(
                case.to_string(),
                json!({
                    "body": want_body,
                    "body_sha256": digest(want_body.as_bytes()),
                    "bytes_b64": URL_SAFE_NO_PAD.encode(&bytes),
                }),
            );
        }
        json!({
            "kind": "perri_queue", "device_id": DEVICE, "host": HOST, "tag": "perri",
            "action_id": ACTION_ID, "created_at_ms": CREATED,
            "cases": cases,
        })
    }

    fn results() -> Value {
        let result = |state: ActState, reason: Option<ActRefusal>, revision: Option<u64>| {
            ServerMsg::DeviceActResult {
                action_id: ACTION_ID.into(),
                host: HOST.into(),
                state,
                reason,
                at_ms: 1_733_400_002_000,
                server_time_ms: 1_733_400_002_050,
                by: None,
                choice: None,
                revision,
                run_id: None,
                tag: None,
            }
        };
        let refused = |r| result(ActState::Refused, Some(r), None);
        json!({
            "answered": result(ActState::Answered, None, Some(8)),
            "received": result(ActState::Received, None, None),
            "perri_off": refused(ActRefusal::PerriOff),
            "not_found": refused(ActRefusal::NotFound),
            "no_effect_on_checks": refused(ActRefusal::NoEffectOnChecks),
            "not_accepted": refused(ActRefusal::NotAccepted),
            "host_unreachable": refused(ActRefusal::HostUnreachable),
            "too_long": refused(ActRefusal::TooLong),
            "malformed": refused(ActRefusal::Malformed),
            "bad_proof": refused(ActRefusal::BadProof),
            "expired": refused(ActRefusal::Expired),
        })
    }

    #[test]
    fn the_perri_queue_frames_match_their_committed_golden_files() {
        check(NAMES[0], &requests());
        check(NAMES[1], &signed_bytes_file());
        check(NAMES[2], &results());
    }

    #[test]
    fn the_perri_queue_goldens_decode_as_the_daemons_own_messages() {
        let sends: std::collections::BTreeMap<String, ClientMsg> =
            serde_json::from_str(&read(NAMES[0])).unwrap();
        assert_eq!(sends.len(), CASES.len());
        for (case, msg) in &sends {
            match msg {
                ClientMsg::DeviceActPerriQueue { op, host, repo, .. } => {
                    let word = match op {
                        PerriQueueVerb::Defer => "defer",
                        PerriQueueVerb::Ignore => "ignore",
                        PerriQueueVerb::Hold => "hold",
                        PerriQueueVerb::Unhide => "unhide",
                        PerriQueueVerb::Unknown => "unknown",
                    };
                    assert_eq!(word, case);
                    assert_eq!((host.as_str(), repo.as_str()), (HOST, "example-org/app"));
                }
                other => panic!("{other:?}"),
            }
        }
        // An argument that is not given is not on the wire at all.
        let unhide = read(NAMES[0]);
        let unhide: Value = serde_json::from_str(&unhide).unwrap();
        let keys: Vec<&str> = unhide["unhide"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        for absent in [
            "reason",
            "deferred_to",
            "until",
            "resurface_on_new_head",
            "until_head_changes",
        ] {
            assert!(
                !keys.contains(&absent),
                "{absent} is on an unhide: {keys:?}"
            );
        }

        let results: std::collections::BTreeMap<String, ServerMsg> =
            serde_json::from_str(&read(NAMES[2])).unwrap();
        for (name, msg) in &results {
            match msg {
                ServerMsg::DeviceActResult {
                    state,
                    reason,
                    revision,
                    ..
                } => match name.as_str() {
                    "answered" => {
                        assert_eq!(
                            (*state, *reason, *revision),
                            (ActState::Answered, None, Some(8))
                        )
                    }
                    "received" => assert_eq!(
                        (*state, *reason, *revision),
                        (ActState::Received, None, None)
                    ),
                    code => {
                        assert_eq!(*state, ActState::Refused, "{code}");
                        assert_eq!(reason.map(|r| r.as_str()), Some(code));
                        assert_eq!(*revision, None, "{code}: a refusal carries no revision");
                    }
                },
                other => panic!("{other:?}"),
            }
        }
        // A result that carries no revision has no `revision` key (what a
        // satellite's executor and every other verb answer is unchanged).
        assert!(!read(NAMES[2]).contains("\"revision\": null"));
    }
}
