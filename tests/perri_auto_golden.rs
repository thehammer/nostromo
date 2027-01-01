//! The golden frames of **Perri's auto mode** (`docs/perri-auto-mode.md`, THE
//! AUTO WIRE): the scope digest vectors, the device verbs and the bytes the
//! signed one covers, the status card, the local frames and the vocabularies.
//!
//! Every file is what serde produces for the daemon's own types. The digest and
//! the signed bytes are also checked against bytes written out here by hand from
//! the contract. The Mac and the phones (job 7b) read the same files. After an
//! intended change to the wire, regenerate them with
//!
//!   UPDATE_GOLDEN=1 cargo test --test perri_auto_golden
//!
//! and review the diff.

use std::collections::BTreeMap;
use std::path::PathBuf;

use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine;
use chrono::{DateTime, Utc};
use ring::rand::SystemRandom;
use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_ASN1_SIGNING};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use nostromo::data::perri_decisions::{AutoSkip, Confidence, ReviewEvent};
use nostromo::ipc::act::proof::PublicKey;
use nostromo::ipc::act::rules::{signed_bytes, Action};
use nostromo::ipc::act::{ActProof, ActRefusal, ActState};
use nostromo::ipc::protocol::{ClientMsg, ServerMsg};
use nostromo::perri_auto::card::card_of;
use nostromo::perri_auto::{
    scope_bytes, scope_digest, AuditEvent, AuditRow, AutoOp, AutoSetError, AutoState, AutoStatus,
    By, DeviceArm, HostEgress, Lapse, Trip, Unavailable, AUTO_RULES_VERSION,
};

/// The same throwaway key A as `act_wire_golden`.
const KEY_A_PKCS8: &str = "MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQg3uWW+2k0yvRFEVkK+g3tNvCd/63xHo/Yl3J9DIjAe7+hRANCAASyDKt9yOgwtdQjjVC3mLz+QmTmKmIFOSHyis8sc9TyLd+saTJ2xtJEeNTn6YeHvOxak+RC0e1LOsc5X2TjKrre";
/// A signature-shaped placeholder: a real ECDSA signature differs every time.
const SIGNATURE_PLACEHOLDER: &str =
    "MEQCIAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8gAiAhIiMkJSYnKCkqKywtLi8wMTIzNDU2Nzg5Ojs8PT4_QA";
const HOST: &str = "mac-b";
const DEVICE: &str = "dev-golden";
const CREATED: u64 = 1_795_000_000_000;
const ARM_ID: &str = "5a1d9e3c-2b7f-4c60-9a8e-1f0b3d5c7e92";
const KEEP_ID: &str = "6b2eaf4d-3c80-4d71-8b9f-2a1c4e6d8fa3";
const OFF_ID: &str = "7c3fb05e-4d91-4e82-9ca0-3b2d5f7e90b4";
/// 2026-11-18T10:26:40.123Z, off the minute on purpose.
const T: i64 = 1_795_000_000_123;
const DAY: i64 = 86_400_000;

/// The files in `tests/fixtures/act/` (`act_wire_golden` lists the folder).
const ACT_NAMES: &[&str] = &[
    "perri-auto-scope-digest-v1.json",
    "perri-auto-scope-digest-v2.json",
    "perri-auto-signed-bytes.json",
    "client-device-act-perri-auto.json",
    "client-device-perri-auto-off.json",
    "server-perri-auto-status.json",
    "server-device-act-result-perri-auto.json",
];
/// The files in `tests/fixtures/perri_decisions/` (`perri_decisions_wire` lists
/// the folder).
const LOCAL_NAMES: &[&str] = &[
    "client-perri-auto.json",
    "server-perri-auto-state.json",
    "server-perri-auto-log-rows.json",
    "auto-skip-vocabulary.json",
];

fn path(name: &str) -> PathBuf {
    let folder = if ACT_NAMES.contains(&name) {
        "act"
    } else {
        assert!(LOCAL_NAMES.contains(&name), "{name} is not listed");
        "perri_decisions"
    };
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(folder)
        .join(name)
}

fn check<T: serde::Serialize>(name: &str, value: &T) {
    let mut want = serde_json::to_string_pretty(value).expect("serialise");
    want.push('\n');
    if std::env::var("UPDATE_GOLDEN").as_deref() == Ok("1") {
        std::fs::write(path(name), &want).unwrap_or_else(|e| panic!("write {name}: {e}"));
        return;
    }
    let have = std::fs::read_to_string(path(name)).unwrap_or_else(|e| {
        panic!("{name} is missing ({e}); generate it with UPDATE_GOLDEN=1 cargo test --test perri_auto_golden")
    });
    assert!(
        have == want,
        "{name} no longer matches what the daemon produces. If the wire change is intended, \
         regenerate with UPDATE_GOLDEN=1 cargo test --test perri_auto_golden.\n\
         --- committed:\n{have}\n--- produced:\n{want}"
    );
}

fn sha_b64(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(bytes))
}

// ── the scope digest ─────────────────────────────────────────────────────────

#[test]
fn the_scope_digest_vectors_match_the_contract_and_differ_by_version() {
    for (version, name) in [
        (1, "perri-auto-scope-digest-v1.json"),
        (2, "perri-auto-scope-digest-v2.json"),
    ] {
        let by_hand = format!("nostromo-perri-auto-scope/2\n{version}\n");
        assert_eq!(scope_bytes(version), by_hand.as_bytes());
        assert_eq!(scope_digest(version), sha_b64(by_hand.as_bytes()));
        assert_eq!(scope_digest(version).len(), 43);
        check(
            name,
            &json!({
                "rules_version": version,
                "bytes_b64": STANDARD.encode(scope_bytes(version)),
                "digest": scope_digest(version),
            }),
        );
    }
    assert_ne!(scope_digest(1), scope_digest(2));
    assert_eq!(AUTO_RULES_VERSION, 1, "a bump needs its own vector here");
}

// ── the device verbs ─────────────────────────────────────────────────────────

fn arm(op: AutoOp, action_id: &str, sig: &str) -> ClientMsg {
    ClientMsg::DeviceActPerriAuto {
        host: HOST.into(),
        op,
        scope_digest: scope_digest(1),
        proof: ActProof {
            action_id: action_id.into(),
            created_at_ms: CREATED,
            sig: sig.into(),
        },
        extra: BTreeMap::new(),
    }
}

fn signed(op: AutoOp, word: &str, action_id: &str) -> Value {
    let rng = SystemRandom::new();
    let der = STANDARD.decode(KEY_A_PKCS8).unwrap();
    let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &der, &rng).unwrap();
    let key = PublicKey::from_bytes(pair.public_key().as_ref()).unwrap();

    let body = format!("{word}\n{}", scope_digest(1));
    let by_hand = format!(
        "nostromo-act/1\nperri_auto\n{DEVICE}\n{HOST}\nperri\n{action_id}\n{CREATED}\n{}",
        sha_b64(body.as_bytes())
    );
    let unsigned = arm(op, action_id, "");
    let bytes = signed_bytes(&Action::of(&unsigned).unwrap(), DEVICE, HOST).unwrap();
    assert_eq!(bytes, by_hand.as_bytes(), "{word}");
    let sig = URL_SAFE_NO_PAD.encode(pair.sign(&rng, &bytes).unwrap().as_ref());
    let msg = arm(op, action_id, &sig);
    let action = Action::of(&msg).unwrap();
    assert!(action.verify(&key, DEVICE, HOST), "{word}");
    assert!(!action.verify(&key, DEVICE, "another-mac"), "{word}");
    assert!(!action.verify(&key, "dev-other", HOST), "{word}");
    json!({
        "kind": "perri_auto", "device_id": DEVICE, "host": HOST, "tag": "perri",
        "action_id": action_id, "created_at_ms": CREATED,
        "body": body,
        "body_sha256": sha_b64(body.as_bytes()),
        "bytes_b64": URL_SAFE_NO_PAD.encode(&bytes),
    })
}

#[test]
fn the_device_verbs_and_the_signed_bytes_match_their_committed_files() {
    check(
        "perri-auto-signed-bytes.json",
        &json!({
            "arm": signed(AutoOp::Arm, "arm", ARM_ID),
            "reconfirm": signed(AutoOp::Reconfirm, "reconfirm", KEEP_ID),
        }),
    );
    let arms = json!({
        "arm": arm(AutoOp::Arm, ARM_ID, SIGNATURE_PLACEHOLDER),
        "reconfirm": arm(AutoOp::Reconfirm, KEEP_ID, SIGNATURE_PLACEHOLDER),
    });
    for frame in ["arm", "reconfirm"] {
        let keys: Vec<&String> = arms[frame].as_object().unwrap().keys().collect();
        assert_eq!(keys, ["host", "op", "proof", "scope_digest", "type"]);
        assert_eq!(arms[frame]["type"], "device_act_perri_auto");
    }
    check("client-device-act-perri-auto.json", &arms);
    let off = ClientMsg::DevicePerriAutoOff {
        host: HOST.into(),
        action_id: OFF_ID.into(),
        device_name: None,
    };
    assert_eq!(
        serde_json::to_value(&off).unwrap(),
        json!({"type": "device_perri_auto_off", "host": HOST, "action_id": OFF_ID}),
        "an off carries no proof and nothing to act on but the host"
    );
    check("client-device-perri-auto-off.json", &off);
}

#[test]
fn an_arm_with_any_extra_field_is_seen_as_such_and_never_written_on() {
    let mut v = serde_json::to_value(arm(AutoOp::Arm, ARM_ID, SIGNATURE_PLACEHOLDER)).unwrap();
    v["rules_version"] = json!(99);
    let msg: ClientMsg = serde_json::from_value(v).unwrap();
    let action = Action::of(&msg).unwrap();
    assert_eq!(action.check_shape(), Err(ActRefusal::Malformed));
    assert!(!serde_json::to_string(&msg).unwrap().contains("99"));
}

// ── the state and its card ───────────────────────────────────────────────────

fn off_state(egress: HostEgress) -> AutoState {
    AutoState {
        state: AutoStatus::Off,
        why_unavailable: None,
        trip: None,
        lapse: None,
        armed_at_ms: None,
        confirmed_at_ms: None,
        reconfirm_due_at_ms: None,
        lapses_at_ms: None,
        ended_at_ms: None,
        armed_by: None,
        ended_by: None,
        posts_since_armed: 0,
        last_post_at_ms: None,
        rules_version: 1,
        scope_digest: scope_digest(1),
        configured_at_mac: false,
        account: "octocat".into(),
        host_egress: egress,
        device_arm: match egress {
            HostEgress::Personal => DeviceArm::NotConfiguredAtMac,
            _ => DeviceArm::AtMacOnly,
        },
    }
}

fn on_state(egress: HostEgress) -> AutoState {
    AutoState {
        state: AutoStatus::On,
        armed_at_ms: Some(T),
        confirmed_at_ms: Some(T),
        reconfirm_due_at_ms: Some(T + 7 * DAY),
        lapses_at_ms: Some(T + 10 * DAY),
        armed_by: Some(By::mac(HOST)),
        posts_since_armed: 3,
        last_post_at_ms: Some(T + 3_600_000),
        configured_at_mac: true,
        device_arm: match egress {
            HostEgress::Personal => DeviceArm::Allowed,
            _ => DeviceArm::AtMacOnly,
        },
        ..off_state(egress)
    }
}

/// `on_state` after a device turned it off.
fn ended_state(egress: HostEgress) -> AutoState {
    AutoState {
        state: AutoStatus::Off,
        reconfirm_due_at_ms: None,
        lapses_at_ms: None,
        ended_at_ms: Some(T + DAY),
        ended_by: Some(By::device("Sample iPhone")),
        ..on_state(egress)
    }
}

/// One state per word of every closed vocabulary in it.
fn states(egress: HostEgress) -> BTreeMap<String, AutoState> {
    let mut out = BTreeMap::new();
    out.insert("off".to_string(), off_state(egress));
    out.insert("on".to_string(), on_state(egress));
    out.insert("off_by_device".to_string(), ended_state(egress));
    out.insert(
        "reconfirm_due".to_string(),
        AutoState {
            state: AutoStatus::ReconfirmDue,
            ..on_state(egress)
        },
    );
    for trip in Trip::ALL {
        out.insert(
            format!("tripped_{}", trip.as_str()),
            AutoState {
                state: AutoStatus::Tripped,
                trip: Some(*trip),
                ended_by: serde_json::from_value(json!({"kind": "trip", "name": ""})).unwrap(),
                ..ended_state(egress)
            },
        );
    }
    for lapse in Lapse::ALL {
        out.insert(
            format!("lapsed_{}", lapse.as_str()),
            AutoState {
                state: AutoStatus::Lapsed,
                lapse: Some(*lapse),
                ended_by: serde_json::from_value(json!({"kind": "lapse", "name": ""})).unwrap(),
                ..ended_state(egress)
            },
        );
    }
    for why in Unavailable::ALL {
        out.insert(
            format!("unavailable_{}", why.as_str()),
            AutoState {
                state: AutoStatus::Unavailable,
                why_unavailable: Some(*why),
                ..off_state(egress)
            },
        );
    }
    out
}

#[test]
fn the_card_matches_its_committed_file_and_a_work_hosts_names_nobody() {
    let mut frames = BTreeMap::new();
    for (group, egress) in [
        ("personal", HostEgress::Personal),
        ("work", HostEgress::Work),
    ] {
        for (name, state) in states(egress) {
            let frame = ServerMsg::PerriAutoStatus {
                host: Some(HOST.into()),
                auto: card_of(&state),
            };
            let v = serde_json::to_value(&frame).unwrap();
            let text = v.to_string();
            for never in ["octocat", "account", "configured_at_mac\":", "grant"] {
                assert!(!text.contains(never), "{group}/{name}: {never}");
            }
            if group == "work" {
                assert!(!text.contains("Sample iPhone"), "{name}");
                assert_eq!(v["auto"]["device_arm"], "at_mac_only", "{name}");
            }
            let back: ServerMsg = serde_json::from_value(v.clone()).unwrap();
            assert_eq!(serde_json::to_value(back).unwrap(), v, "{group}/{name}");
            frames.insert(format!("{group}_{name}"), v);
        }
    }
    check("server-perri-auto-status.json", &frames);
}

#[test]
fn the_results_match_their_committed_file() {
    let result = |id: &str, state, reason, choice: Option<&str>| ServerMsg::DeviceActResult {
        action_id: id.into(),
        host: HOST.into(),
        state,
        reason,
        at_ms: 1_795_000_001_000,
        server_time_ms: 1_795_000_001_050,
        by: choice.map(|_| "Sample iPhone".to_string()),
        choice: choice.map(str::to_owned),
        revision: None,
        run_id: None,
        tag: None,
    };
    let answered = |id, choice| result(id, ActState::Answered, None, Some(choice));
    let refused = |r| result(ARM_ID, ActState::Refused, Some(r), None);
    check(
        "server-device-act-result-perri-auto.json",
        &json!({
            "on": answered(ARM_ID, "on"),
            "reconfirmed": answered(KEEP_ID, "reconfirmed"),
            "off": answered(OFF_ID, "off"),
            "off_host_unreachable":
                result(OFF_ID, ActState::Refused, Some(ActRefusal::HostUnreachable), None),
            "off_kind_not_allowed":
                result(OFF_ID, ActState::Refused, Some(ActRefusal::KindNotAllowed), None),
            "auto_unavailable": refused(ActRefusal::AutoUnavailable),
            "scope_changed": refused(ActRefusal::ScopeChanged),
            "not_configured_at_mac": refused(ActRefusal::NotConfiguredAtMac),
            "kind_not_allowed": refused(ActRefusal::KindNotAllowed),
            "not_open": refused(ActRefusal::NotOpen),
            "egress_metadata": refused(ActRefusal::EgressMetadata),
        }),
    );
}

// ── the local frames ─────────────────────────────────────────────────────────

#[test]
fn the_local_verbs_match_their_committed_file() {
    let set =
        |enabled, reconfirm, digest: Option<String>, nonce: Option<&str>| ClientMsg::PerriAutoSet {
            request_id: "req-2".into(),
            enabled,
            reconfirm,
            scope_digest: digest,
            operator_nonce: nonce.map(str::to_owned),
        };
    check(
        "client-perri-auto.json",
        &json!({
            "get": ClientMsg::PerriAutoGet { request_id: "req-1".into() },
            "arm": set(true, false, Some(scope_digest(1)), Some("sample-nonce")),
            "keep_on": set(true, true, Some(scope_digest(1)), Some("sample-nonce")),
            "off": set(false, false, None, None),
            "log": ClientMsg::PerriAutoLog {
                request_id: "req-3".into(), since_ms: Some(T), limit: 200,
            },
            "log_newest": ClientMsg::PerriAutoLog {
                request_id: "req-4".into(), since_ms: None, limit: 50,
            },
        }),
    );
}

#[test]
fn the_local_state_matches_its_committed_file() {
    let frame = |request_id: Option<&str>, auto, error| {
        serde_json::to_value(ServerMsg::PerriAutoState {
            request_id: request_id.map(str::to_owned),
            auto,
            error,
        })
        .unwrap()
    };
    let mut frames = BTreeMap::new();
    for (name, state) in states(HostEgress::Work) {
        frames.insert(name, frame(None, Some(state), None));
    }
    frames.insert(
        "reply".into(),
        frame(Some("req-1"), Some(on_state(HostEgress::Personal)), None),
    );
    frames.insert(
        "standalone".into(),
        frame(None, Some(off_state(HostEgress::Standalone)), None),
    );
    for e in AutoSetError::ALL {
        let auto = (*e != AutoSetError::NotOperatorApp).then(|| off_state(HostEgress::Personal));
        frames.insert(
            format!("error_{}", e.as_str()),
            frame(Some("req-2"), auto, Some(*e)),
        );
    }
    for (name, v) in &frames {
        assert!(!v.to_string().contains("grant"), "{name}");
    }
    assert!(frames["error_not_operator_app"].get("auto").is_none());
    check("server-perri-auto-state.json", &frames);
}

#[test]
fn the_audit_rows_match_their_committed_file() {
    let at: DateTime<Utc> = DateTime::from_timestamp_millis(T).unwrap();
    let person = |event| AuditRow {
        by: Some(By::mac(HOST)),
        rules_version: Some(1),
        ..AuditRow::new(at, event)
    };
    let pr = |event| AuditRow {
        decision_id: Some("AbCdEfGhIjKlMnOpQrStUv".into()),
        repo: Some("owner/repo".into()),
        number: Some(42),
        head: Some("0123456789abcdef0123456789abcdef01234567".into()),
        ..AuditRow::new(at, event)
    };
    let posted = |event| AuditRow {
        review_event: Some(ReviewEvent::Approve),
        text_sha256: Some(sha_b64(b"")),
        confidence: Some(Confidence::High),
        ..pr(event)
    };
    let rows = AuditEvent::ALL
        .iter()
        .map(|event| match event {
            AuditEvent::Tripped | AuditEvent::Lapsed => AuditRow {
                by: serde_json::from_value(json!({
                    "kind": if *event == AuditEvent::Tripped { "trip" } else { "lapse" },
                    "name": "",
                }))
                .unwrap(),
                reason: Some(
                    if *event == AuditEvent::Tripped {
                        "github_refused"
                    } else {
                        "not_reconfirmed"
                    }
                    .into(),
                ),
                ..person(*event)
            },
            AuditEvent::Posted => AuditRow {
                review_id: Some(1_234_567_890),
                ..posted(*event)
            },
            AuditEvent::NotPosted => AuditRow {
                code: Some("head_moved".into()),
                ..posted(*event)
            },
            AuditEvent::Skipped => AuditRow {
                reason: Some("unsafe_text".into()),
                ..pr(*event)
            },
            _ => person(*event),
        })
        .collect();
    check(
        "server-perri-auto-log-rows.json",
        &json!({
            "rows": ServerMsg::PerriAutoLogRows { request_id: "req-3".into(), rows },
            "empty": ServerMsg::PerriAutoLogRows { request_id: "req-4".into(), rows: vec![] },
        }),
    );
}

#[test]
fn the_skip_words_match_their_committed_file() {
    let words: Vec<&str> = AutoSkip::ALL.iter().map(|s| s.as_str()).collect();
    for s in AutoSkip::ALL {
        assert_eq!(serde_json::to_value(s).unwrap(), json!(s.as_str()));
    }
    for kept in ["repo_not_allowed", "rate_limit", "work_host"] {
        assert!(words.contains(&kept), "{kept} stays for older readers");
    }
    check("auto-skip-vocabulary.json", &json!({ "auto_skip": words }));
}

#[test]
fn a_newer_daemons_words_decode_as_unknown_and_never_fail_a_frame() {
    let mut v = serde_json::to_value(ServerMsg::PerriAutoStatus {
        host: Some(HOST.into()),
        auto: card_of(&ended_state(HostEgress::Personal)),
    })
    .unwrap();
    v["auto"]["state"] = json!("hibernating");
    v["auto"]["trip"] = json!("solar_flare");
    v["auto"]["device_arm"] = json!("ask_later");
    match serde_json::from_value::<ServerMsg>(v).unwrap() {
        ServerMsg::PerriAutoStatus { auto, .. } => {
            assert_eq!(auto.state, AutoStatus::Unknown);
            assert_eq!(auto.trip, Some(Trip::Unknown));
            assert_eq!(auto.device_arm, DeviceArm::Unknown);
        }
        other => panic!("{other:?}"),
    }
}
