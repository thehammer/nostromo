//! The golden frames of **new sessions from devices**
//! (`docs/new-session-from-devices.md`): the bytes a `session_create` signs,
//! for every absent and present combination of its optional fields, and the
//! frames a phone sends and is sent. The phone apps pin against these files.
//!
//! The signed bytes are checked against bytes written out here by hand from the
//! contract. After an intended change to the wire, regenerate with
//!
//!   UPDATE_GOLDEN=1 cargo test --test act_session_golden
//!
//! and review the diff.

use std::path::PathBuf;

use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine;
use ring::rand::SystemRandom;
use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_ASN1_SIGNING};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use nostromo::ipc::act::proof::PublicKey;
use nostromo::ipc::act::rules::{signed_bytes, Action};
use nostromo::ipc::act::{ActProof, ActState};
use nostromo::ipc::protocol::{
    ClientMsg, ModelFamilyWire, NewSessionAgent, NewSessionGate, ServerMsg,
};

/// The same throwaway key A as `act_wire_golden`.
const KEY_A_PKCS8: &str = "MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQg3uWW+2k0yvRFEVkK+g3tNvCd/63xHo/Yl3J9DIjAe7+hRANCAASyDKt9yOgwtdQjjVC3mLz+QmTmKmIFOSHyis8sc9TyLd+saTJ2xtJEeNTn6YeHvOxak+RC0e1LOsc5X2TjKrre";
/// A signature-shaped placeholder: a real ECDSA signature differs every time.
const SIGNATURE_PLACEHOLDER: &str =
    "MEQCIAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8gAiAhIiMkJSYnKCkqKywtLi8wMTIzNDU2Nzg5Ojs8PT4_QA";
const HOST: &str = "mac-b";
const DEVICE: &str = "dev-golden";
const CREATED: u64 = 1_795_000_000_000;
const ACTION: &str = "9b1f6c52-8d14-4a70-b3ce-2f90a7d5e461";

/// The files in `tests/fixtures/act/` (`act_wire_golden` lists the folder).
const NAMES: &[&str] = &[
    "session-create-signed-bytes.json",
    "client-device-act-session-create.json",
    "server-new-session-options.json",
    "server-device-sessions-card.json",
    "server-device-act-result-session.json",
];

fn check<T: serde::Serialize>(name: &str, value: &T) {
    assert!(NAMES.contains(&name), "{name} is not listed");
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/act")
        .join(name);
    let mut want = serde_json::to_string_pretty(value).expect("serialise");
    want.push('\n');
    if std::env::var("UPDATE_GOLDEN").as_deref() == Ok("1") {
        std::fs::write(&path, &want).unwrap_or_else(|e| panic!("write {name}: {e}"));
        return;
    }
    let have = std::fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!("{name} is missing ({e}); generate it with UPDATE_GOLDEN=1 cargo test --test act_session_golden")
    });
    assert!(
        have == want,
        "{name} no longer matches what the daemon produces. If the wire change is intended, \
         regenerate with UPDATE_GOLDEN=1 cargo test --test act_session_golden.\n\
         --- committed:\n{have}\n--- produced:\n{want}"
    );
}

type Fields = [Option<&'static str>; 4];

fn create(fields: Fields, sig: &str) -> ClientMsg {
    let [project, model, effort, label] = fields.map(|f| f.map(str::to_string));
    ClientMsg::DeviceActSessionCreate {
        host: HOST.into(),
        agent: "cody".into(),
        project,
        model,
        effort,
        label,
        proof: ActProof {
            action_id: ACTION.into(),
            created_at_ms: CREATED,
            sig: sig.into(),
        },
        extra: Default::default(),
    }
}

/// The signed body by hand: agent, project, model, effort, label, each
/// `-\n` when absent, else `{byte length}:{value}\n`.
fn body_by_hand(fields: Fields) -> String {
    let mut body = String::from("4:cody\n");
    for field in fields {
        match field {
            Some(v) => body.push_str(&format!("{}:{v}\n", v.len())),
            None => body.push_str("-\n"),
        }
    }
    body
}

#[test]
fn every_absent_and_present_combination_signs_the_bytes_written_here() {
    let rng = SystemRandom::new();
    let der = STANDARD.decode(KEY_A_PKCS8).unwrap();
    let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &der, &rng).unwrap();
    let key = PublicKey::from_bytes(pair.public_key().as_ref()).unwrap();
    // A non-ASCII label: the length is in bytes.
    let present = ["blog", "sonnet", "high", "Café notes"];

    let mut vectors = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for mask in 0..16u8 {
        let fields: Fields = std::array::from_fn(|i| (mask & (1 << i) != 0).then(|| present[i]));
        let body = body_by_hand(fields);
        let by_hand = format!(
            "nostromo-act/1\nsession_create\n{DEVICE}\n{HOST}\nnew_session\n{ACTION}\n{CREATED}\n{}",
            URL_SAFE_NO_PAD.encode(Sha256::digest(body.as_bytes()))
        );
        let unsigned = create(fields, "");
        let bytes = signed_bytes(&Action::of(&unsigned).unwrap(), DEVICE, HOST).unwrap();
        assert_eq!(bytes, by_hand.as_bytes(), "mask {mask}");

        let sig = URL_SAFE_NO_PAD.encode(pair.sign(&rng, &bytes).unwrap().as_ref());
        let signed = create(fields, &sig);
        assert!(Action::of(&signed).unwrap().verify(&key, DEVICE, HOST));
        assert!(!Action::of(&signed)
            .unwrap()
            .verify(&key, DEVICE, "another-mac"));

        assert!(seen.insert(body.clone()), "two combinations sign alike");
        let [project, model, effort, label] = fields;
        vectors.push(json!({
            "agent": "cody",
            "project": project,
            "model": model,
            "effort": effort,
            "label": label,
            "body": body,
            "signed_bytes": by_hand,
        }));
    }
    check(
        "session-create-signed-bytes.json",
        &json!({
            "device_id": DEVICE,
            "host": HOST,
            "action_id": ACTION,
            "created_at_ms": CREATED,
            "vectors": vectors,
        }),
    );
    let frame = serde_json::to_value(create(
        [None, Some("sonnet"), None, Some("Café notes")],
        SIGNATURE_PLACEHOLDER,
    ))
    .unwrap();
    assert_eq!(frame["project"], Value::Null, "no codebase is null");
    check("client-device-act-session-create.json", &frame);
}

#[test]
fn the_frames_a_phone_is_sent() {
    check(
        "server-new-session-options.json",
        &ServerMsg::NewSessionOptions {
            host: Some(HOST.into()),
            request_id: "r1".into(),
            gate: NewSessionGate::Open,
            agents: vec![NewSessionAgent {
                name: "cody".into(),
                model: Some("sonnet".into()),
                effort: Some("high".into()),
            }],
            default_agent: Some("cody".into()),
            models: vec![ModelFamilyWire {
                alias: "sonnet".into(),
                display_name: "Sonnet".into(),
                resolved: None,
                efforts: vec!["low".into(), "high".into()],
                rank: 1,
            }],
            projects: vec!["blog".into(), "notes-app".into()],
            truncated: false,
        },
    );
    check(
        "server-device-sessions-card.json",
        &ServerMsg::DeviceSessionsCard {
            host: Some(HOST.into()),
            supported: true,
            gate: NewSessionGate::SwitchedOff,
        },
    );
    check(
        "server-device-act-result-session.json",
        &ServerMsg::DeviceActResult {
            action_id: ACTION.into(),
            host: HOST.into(),
            state: ActState::SessionStarted,
            reason: None,
            at_ms: CREATED,
            server_time_ms: CREATED,
            by: None,
            choice: None,
            revision: None,
            run_id: None,
            tag: Some("cody-1a2b3c4d".into()),
        },
    );
}
