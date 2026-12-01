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

#[tokio::test]
async fn the_fixture_directory_holds_exactly_the_files_built_here() {
    let f = fixtures().await;
    let mut want: Vec<String> = f
        .client
        .iter()
        .map(|(n, _)| n.to_string())
        .chain(f.server.iter().map(|(n, _)| n.to_string()))
        .chain(f.future.iter().map(|(n, _)| n.to_string()))
        .collect();
    want.sort();
    let mut have: Vec<String> = std::fs::read_dir(dir())
        .expect("fixture directory")
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    have.sort();
    assert_eq!(have, want, "a stale or unlisted fixture");
}
