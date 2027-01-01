//! The wire of device answers to decisions as committed fixtures, built from the
//! real serialiser: `tests/fixtures/act/*` (the card digest vectors, the decide
//! verb and its signed bytes, the request and resolved frames with their new
//! facts, the switch and the result frames). The Mac and Kit decode these in
//! their Swift tests, so each digest is checked here against the bytes the
//! contract names (`docs/device-decisions.md`), written out independently of the
//! daemon.
//!
//! Regenerate with `UPDATE_GOLDEN=1 cargo test --test act_decide_golden`.

use std::path::PathBuf;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use nostromo::ipc::act::decide::decision_card_digest;
use nostromo::ipc::act::proof::action_bytes;
use nostromo::ipc::act::rules::body_sha256;
use nostromo::ipc::act::{ActProof, ActRefusal, ActState};
use nostromo::ipc::protocol::{
    ClientMsg, DecisionChoice, DecisionResolution, DecisionStay, DeviceDecisionAnswer,
    DeviceDecisionsError, ServerMsg,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

/// The files this test commits (`tests/act_wire_golden.rs` lists them too, so a
/// stale file in the directory is caught).
const FILES: &[&str] = &[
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

fn dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/act")
}

fn updating() -> bool {
    std::env::var("UPDATE_GOLDEN").as_deref() == Ok("1")
}

fn check<T: serde::Serialize>(name: &str, value: &T) {
    let mut want = serde_json::to_string_pretty(value).expect("serialise");
    want.push('\n');
    if updating() {
        std::fs::create_dir_all(dir()).unwrap();
        std::fs::write(dir().join(name), &want).unwrap_or_else(|e| panic!("write {name}: {e}"));
        return;
    }
    let have = std::fs::read_to_string(dir().join(name)).unwrap_or_else(|e| {
        panic!("{name} is missing ({e}); generate it with UPDATE_GOLDEN=1 cargo test --test act_decide_golden")
    });
    assert!(
        have == want,
        "{name} no longer matches what the daemon produces. If the wire change is intended, \
         regenerate with UPDATE_GOLDEN=1 and check the Swift fixture tests still pass.\n\
         --- committed:\n{have}\n--- produced:\n{want}"
    );
}

const REQUEST_ID: &str = "7b2f5f3e-3a58-4c1e-9e53-0f6c1d2a9b11";
const ACTION_ID: &str = "6f1c2a3e-8b4d-4e5f-9a6b-7c8d9e0f1a2b";
const PLACEHOLDER_SIG: &str = "MEUCIQDplaceholdersignaturefordecodingtestsonlyAiBwcGxhY2Vob2xkZXI";

fn choice(id: &str, label: &str, detail: Option<&str>) -> DecisionChoice {
    DecisionChoice {
        id: id.into(),
        label: label.into(),
        detail: detail.map(str::to_owned),
        is_default: false,
    }
}

/// The bytes the contract names, written out here independently of the daemon.
fn contract_bytes(
    request_id: &str,
    deadline_ms: Option<i64>,
    prompt: &str,
    detail: Option<&str>,
    choices: &[DecisionChoice],
) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"nostromo-decision-card/1\n");
    out.extend_from_slice(request_id.as_bytes());
    out.push(b'\n');
    if let Some(ms) = deadline_ms {
        out.extend_from_slice(ms.to_string().as_bytes());
    }
    out.push(b'\n');
    let len_text = |out: &mut Vec<u8>, t: &str| {
        out.extend_from_slice(format!("{}:", t.len()).as_bytes());
        out.extend_from_slice(t.as_bytes());
    };
    len_text(&mut out, prompt);
    out.push(b'\n');
    len_text(&mut out, detail.unwrap_or(""));
    out.push(b'\n');
    out.extend_from_slice(format!("{}\n", choices.len()).as_bytes());
    for c in choices {
        len_text(&mut out, &c.id);
        out.push(b'\t');
        len_text(&mut out, &c.label);
        out.push(b'\t');
        len_text(&mut out, c.detail.as_deref().unwrap_or(""));
        out.push(b'\n');
    }
    out
}

fn vector(
    name: &str,
    deadline_ms: Option<i64>,
    prompt: &str,
    detail: Option<&str>,
    choices: Vec<DecisionChoice>,
) {
    vector_with_wire_deadline(name, deadline_ms, None, prompt, detail, choices);
}

/// As `vector`, and with the deadline as the frame carries it (`deadline_text`), for a reader that
/// parses the string: it must arrive at `deadline_ms`.
fn vector_with_wire_deadline(
    name: &str,
    deadline_ms: Option<i64>,
    deadline_text: Option<&str>,
    prompt: &str,
    detail: Option<&str>,
    choices: Vec<DecisionChoice>,
) {
    let bytes = contract_bytes(REQUEST_ID, deadline_ms, prompt, detail, &choices);
    let digest = decision_card_digest(REQUEST_ID, deadline_ms, prompt, detail, &choices);
    assert_eq!(digest, URL_SAFE_NO_PAD.encode(Sha256::digest(&bytes)));
    assert_eq!(digest.len(), 43);
    let mut value = json!({
        "request_id": REQUEST_ID,
        "deadline_ms": deadline_ms,
        "prompt": prompt,
        "detail": detail,
        "choices": choices,
        "bytes_b64": URL_SAFE_NO_PAD.encode(&bytes),
        "digest": digest,
    });
    if let Some(text) = deadline_text {
        value["deadline"] = json!(text);
    }
    check(name, &value);
}

const DEADLINE: i64 = 1_733_400_900_000;

#[test]
fn the_card_digest_vectors_are_committed() {
    vector(
        "decision-card-digest-basic.json",
        Some(DEADLINE),
        "Ship it?",
        None,
        vec![choice("yes", "Yes", None), choice("no", "No", None)],
    );
    vector(
        "decision-card-digest-detail-and-choice-detail.json",
        Some(DEADLINE),
        "Which database?",
        Some("The migration runs tonight.\nTake your time."),
        vec![
            choice("pg", "Postgres", Some("the default")),
            choice("my", "MySQL", None),
            choice("sq", "SQLite", Some("dev only")),
        ],
    );
    vector(
        "decision-card-digest-unicode.json",
        Some(DEADLINE),
        "Déployer ? 🚀",
        Some("日本語の説明"),
        vec![
            choice("oui", "Oui ✅", Some("é")),
            choice("non", "Non", None),
        ],
    );
    // Combining marks and a variation selector: the UTF-8 length (what the digest counts) differs from
    // the number of characters a Swift `String` reports.
    vector(
        "decision-card-digest-combining-marks.json",
        Some(DEADLINE),
        "Re\u{301}sume\u{301} \u{2764}\u{fe0f} ready?",
        Some("e\u{301}"),
        vec![
            choice("oui", "Oui e\u{301}", Some("\u{2714}\u{fe0f}")),
            choice("non", "Non", None),
        ],
    );
    vector(
        "decision-card-digest-no-deadline.json",
        None,
        "Continue?",
        None,
        vec![choice("go", "Go", None), choice("stop", "Stop", None)],
    );
}

/// A deadline whose milliseconds a reader that goes through a floating-point `seconds * 1000` truncates
/// (`...035` reads as `...034`): the frame carries `.035Z` and the digest hashes `...035`.
#[test]
fn a_sub_second_deadline_vector_ties_the_wire_string_to_the_hashed_milliseconds() {
    const MS: i64 = 1_733_400_900_035;
    const TEXT: &str = "2024-12-05T12:15:00.035Z";
    let at = chrono::DateTime::from_timestamp_millis(MS).expect("a valid instant");
    assert_eq!(serde_json::to_value(at).unwrap(), json!(TEXT));
    vector_with_wire_deadline(
        "decision-card-digest-subsecond-deadline.json",
        Some(MS),
        Some(TEXT),
        "Ship it?",
        None,
        vec![choice("yes", "Yes", None), choice("no", "No", None)],
    );
}

#[test]
fn the_decide_verb_and_its_signed_bytes_are_committed() {
    let digest = decision_card_digest(
        REQUEST_ID,
        Some(DEADLINE),
        "Ship it?",
        None,
        &[choice("yes", "Yes", None), choice("no", "No", None)],
    );
    let (device_id, host, tag) = ("dev-golden", "studio", "cody-1");
    let created = 1_733_400_001_000u64;
    let body = format!("{REQUEST_ID}\n{digest}\nchoice:yes");
    let body_hash = body_sha256(body.as_bytes());
    let bytes = action_bytes(
        "decide", device_id, host, tag, ACTION_ID, created, &body_hash,
    )
    .unwrap();
    check(
        "decide-signed-bytes.json",
        &json!({
            "kind": "decide", "device_id": device_id, "host": host, "tag": tag,
            "action_id": ACTION_ID, "created_at_ms": created,
            "request_id": REQUEST_ID, "card_digest": digest,
            "answer": "choice:yes",
            "body": body,
            "bytes_b64": URL_SAFE_NO_PAD.encode(&bytes),
            "body_sha256": body_hash,
            "dismiss_body": format!("{REQUEST_ID}\n{digest}\ndismiss"),
        }),
    );
    let proof = ActProof {
        action_id: ACTION_ID.into(),
        created_at_ms: created,
        // A placeholder: a fresh ECDSA signature differs every time.
        sig: PLACEHOLDER_SIG.into(),
    };
    let msg = |answer| ClientMsg::DeviceActDecide {
        host: host.into(),
        tag: tag.into(),
        request_id: REQUEST_ID.into(),
        card_digest: digest.clone(),
        answer,
        proof: proof.clone(),
    };
    check(
        "client-device-act-decide.json",
        &msg(DeviceDecisionAnswer::Choice {
            choice_id: "yes".into(),
        }),
    );
    check(
        "client-device-act-decide-dismiss.json",
        &msg(DeviceDecisionAnswer::Dismiss),
    );
    // An answer that is neither decodes `unknown`: the shape check refuses it
    // `malformed` before the signature is looked at.
    let other: ClientMsg = serde_json::from_value(json!({
        "type": "device_act_decide", "host": host, "tag": tag,
        "request_id": REQUEST_ID, "card_digest": digest,
        "answer": { "kind": "free_text", "text": "hello" },
        "proof": { "action_id": ACTION_ID, "created_at_ms": created, "sig": "x" }
    }))
    .unwrap();
    assert!(matches!(
        other,
        ClientMsg::DeviceActDecide {
            answer: DeviceDecisionAnswer::Unknown,
            ..
        }
    ));
}

fn request(
    devices_may_answer: bool,
    stays: Option<DecisionStay>,
    you_may_answer: bool,
) -> ServerMsg {
    ServerMsg::DecisionRequest {
        tag: "cody-1".into(),
        request_id: REQUEST_ID.into(),
        prompt: "Ship it?".into(),
        detail: None,
        choices: vec![choice("yes", "Yes", None), choice("no", "No", None)],
        context_pane_id: None,
        host: None,
        deadline: chrono::DateTime::from_timestamp_millis(DEADLINE),
        agent_class: None,
        operator_presence: None,
        repo: None,
        repo_owner: None,
        devices_may_answer,
        stays_on_host: stays,
        you_may_answer,
    }
}

#[test]
fn the_request_resolved_switch_and_result_frames_are_committed() {
    check(
        "server-decision-request-device-facts.json",
        &json!({
            // Nothing new: byte-identical to a frame from before the facts.
            "plain": request(false, None, false),
            "devices_may_answer": request(true, None, false),
            "you_may_answer": request(true, None, true),
            "stays_too_many_choices": request(false, Some(DecisionStay::TooManyChoices), false),
            "stays_too_long": request(false, Some(DecisionStay::TooLong), false),
            "stays_hidden_characters": request(false, Some(DecisionStay::HiddenCharacters), false),
        }),
    );
    let resolved =
        |resolution, choice_id: Option<&str>, by: Option<&str>| ServerMsg::DecisionResolved {
            tag: "cody-1".into(),
            request_id: REQUEST_ID.into(),
            resolution,
            choice_id: choice_id.map(str::to_owned),
            host: None,
            by_device: by.map(str::to_owned),
        };
    check(
        "server-decision-resolved-by-device.json",
        &json!([
            resolved(
                DecisionResolution::Answered,
                Some("yes"),
                Some("Sample iPhone")
            ),
            resolved(DecisionResolution::Dismissed, None, Some("Sample iPad")),
            // The Mac answered (or it timed out): no `by_device`.
            resolved(DecisionResolution::Answered, Some("no"), None),
            resolved(DecisionResolution::Timeout, None, None),
        ]),
    );
    check(
        "server-device-decisions-state.json",
        &json!([
            ServerMsg::DeviceDecisionsState {
                request_id: Some("req-1".into()),
                enabled: Some(true),
                error: None,
            },
            ServerMsg::DeviceDecisionsState {
                request_id: None,
                enabled: Some(false),
                error: None,
            },
            ServerMsg::DeviceDecisionsState {
                request_id: Some("req-2".into()),
                enabled: None,
                error: Some(DeviceDecisionsError::NotOperatorApp),
            },
            ServerMsg::DeviceDecisionsState {
                request_id: Some("req-3".into()),
                enabled: Some(false),
                error: Some(DeviceDecisionsError::SaveFailed),
            },
        ]),
    );
    check(
        "client-device-decisions-set.json",
        &json!([
            ClientMsg::DeviceDecisionsSet {
                request_id: "req-1".into(),
                enabled: true,
                operator_nonce: Some("nonce-1".into()),
            },
            ClientMsg::DeviceDecisionsGet {
                request_id: "req-2".into(),
            },
        ]),
    );
    let result =
        |state: ActState, reason: Option<ActRefusal>, by: Option<&str>, choice: Option<&str>| {
            ServerMsg::DeviceActResult {
                action_id: ACTION_ID.into(),
                host: "studio".into(),
                state,
                reason,
                at_ms: 1_733_400_002_000,
                server_time_ms: 1_733_400_002_050,
                by: by.map(str::to_owned),
                choice: choice.map(str::to_owned),
                revision: None,
                run_id: None,
                tag: None,
            }
        };
    let refused = |r| result(ActState::Refused, Some(r), None, None);
    check(
        "server-device-act-result-decide.json",
        &json!({
            "answered": result(ActState::Answered, None, Some("Sample iPhone"), Some("yes")),
            "answered_dismiss": result(ActState::Answered, None, Some("Sample iPhone"), None),
            "answered_elsewhere_by_the_mac": result(ActState::AnsweredElsewhere, None, Some("studio"), Some("no")),
            "answered_elsewhere_by_a_device": result(ActState::AnsweredElsewhere, None, Some("Sample iPad"), Some("yes")),
            "decisions_off": refused(ActRefusal::DecisionsOff),
            "focus_closed": refused(ActRefusal::FocusClosed),
            "not_answerable": refused(ActRefusal::NotAnswerable),
            "request_changed": refused(ActRefusal::RequestChanged),
            "timed_out": refused(ActRefusal::TimedOut),
            "not_pending": refused(ActRefusal::NotPending),
            "malformed": refused(ActRefusal::Malformed),
            "clock_skew": refused(ActRefusal::ClockSkew),
        }),
    );
}

#[test]
fn a_frame_without_the_new_facts_is_byte_identical_to_one_from_before() {
    let plain = serde_json::to_value(request(false, None, false)).unwrap();
    let obj = plain.as_object().unwrap();
    for absent in ["devices_may_answer", "stays_on_host", "you_may_answer"] {
        assert!(!obj.contains_key(absent), "{absent} is omitted when unset");
    }
    let resolved = serde_json::to_value(ServerMsg::DecisionResolved {
        tag: "t".into(),
        request_id: "r".into(),
        resolution: DecisionResolution::Timeout,
        choice_id: None,
        host: None,
        by_device: None,
    })
    .unwrap();
    assert!(!resolved.as_object().unwrap().contains_key("by_device"));
    // A frame from before the facts decodes with them unset.
    let old: ServerMsg = serde_json::from_value(json!({
        "type": "decision_request", "tag": "t", "request_id": "r", "prompt": "p",
        "choices": [{ "id": "a", "label": "A" }]
    }))
    .unwrap();
    assert!(matches!(
        old,
        ServerMsg::DecisionRequest {
            devices_may_answer: false,
            stays_on_host: None,
            you_may_answer: false,
            ..
        }
    ));
}

#[test]
fn every_new_enum_decodes_a_value_it_does_not_know() {
    let stay: DecisionStay = serde_json::from_value(json!("from_the_future")).unwrap();
    assert_eq!(stay, DecisionStay::Unknown);
    let err: DeviceDecisionsError = serde_json::from_value(json!("from_the_future")).unwrap();
    assert_eq!(err, DeviceDecisionsError::Unknown);
    let answer: DeviceDecisionAnswer =
        serde_json::from_value(json!({ "kind": "from_the_future" })).unwrap();
    assert_eq!(answer, DeviceDecisionAnswer::Unknown);
    // A stay a newer daemon adds does not fail a request frame: it reads `unknown`.
    let frame: ServerMsg = serde_json::from_value(json!({
        "type": "decision_request", "tag": "t", "request_id": "r", "prompt": "p",
        "choices": [], "stays_on_host": "from_the_future"
    }))
    .unwrap();
    assert!(matches!(
        frame,
        ServerMsg::DecisionRequest {
            stays_on_host: Some(DecisionStay::Unknown),
            ..
        }
    ));
}

#[test]
fn the_files_listed_are_the_files_committed_here() {
    let mut have: Vec<String> = std::fs::read_dir(dir())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    for name in FILES {
        assert!(have.iter().any(|h| h == name), "{name} is not committed");
    }
    have.retain(|h| FILES.contains(&h.as_str()));
    assert_eq!(have.len(), FILES.len());
}

#[test]
fn no_fixture_holds_a_secret_or_a_real_name() {
    for name in FILES {
        let text: String = if updating() {
            continue;
        } else {
            std::fs::read_to_string(dir().join(name)).unwrap()
        };
        let lower = text.to_lowercase();
        assert!(
            !lower.contains("private") && !lower.contains("secret") && !lower.contains("token"),
            "{name} mentions a credential"
        );
        let _: Value = serde_json::from_str(&text).unwrap();
    }
}

/// What the primary writes to a paired device (`you_may_answer`, stamped per
/// connection; `devices_may_answer` is never sent to a peer), as committed frames.
#[test]
fn the_request_a_paired_device_is_sent_is_committed_with_you_may_answer() {
    let at_host = |mut m: ServerMsg, name: &str| {
        if let ServerMsg::DecisionRequest { host, .. } = &mut m {
            *host = Some(name.to_string());
        }
        m
    };
    let frames = json!({
        // A device that may not answer is sent what it was sent before the field.
        "may_not_answer": request(false, None, false),
        "own_session": request(false, None, true),
        "satellite_session": at_host(request(false, None, true), "sample-mac"),
        "stays_on_host": request(false, Some(DecisionStay::TooLong), false),
    });
    check("server-decision-request-you-may-answer.json", &frames);
    // The facts a peer is sent omit `devices_may_answer` in every shape.
    for (name, frame) in frames.as_object().unwrap() {
        assert!(
            frame.get("devices_may_answer").is_none(),
            "{name} carries devices_may_answer"
        );
    }
    // And a frame without the field decodes as "may not answer".
    let plain: ServerMsg = serde_json::from_value(frames["may_not_answer"].clone()).unwrap();
    assert!(matches!(
        plain,
        ServerMsg::DecisionRequest {
            you_may_answer: false,
            ..
        }
    ));
    let yes: ServerMsg = serde_json::from_value(frames["own_session"].clone()).unwrap();
    assert!(matches!(
        yes,
        ServerMsg::DecisionRequest {
            you_may_answer: true,
            devices_may_answer: false,
            ..
        }
    ));
}

/// A work satellite's decision in full, as the primary writes it to an accepted
/// Act phone (`docs/device-decisions.md`, "Work hosts"): the pseudonymous tag the
/// phone signs, the request id, the text, the choices with their real ids and the
/// host it lives on. Never on any other path.
#[test]
fn the_device_decision_card_a_work_host_sends_is_committed() {
    let full = ServerMsg::DeviceDecisionCard {
        tag: "f-0a1b2c3d".into(),
        request_id: REQUEST_ID.into(),
        prompt: "Which database should the migration target?".into(),
        detail: Some("It is irreversible once run.".into()),
        choices: vec![
            choice("alpha", "Alpha store", Some("The older one")),
            choice("beta", "Beta store", None),
        ],
        host: Some("sample-work".into()),
        deadline: chrono::DateTime::from_timestamp_millis(DEADLINE),
        agent_class: Some(nostromo::push::wire::AgentClass::Mother),
        stays_on_host: None,
    };
    // Only what is needed: no detail, no deadline, no agent, one choice.
    let minimal = ServerMsg::DeviceDecisionCard {
        tag: "f-0a1b2c3d".into(),
        request_id: REQUEST_ID.into(),
        prompt: "Ship it?".into(),
        detail: None,
        choices: vec![choice("yes", "Yes", None)],
        host: None,
        deadline: None,
        agent_class: None,
        stays_on_host: None,
    };
    let frames = json!({ "full": full, "minimal": minimal });
    check("server-device-decision-card.json", &frames);

    // The wire contract, written out here and not asked of the daemon.
    let full = &frames["full"];
    assert_eq!(full["type"], "device_decision_card");
    assert_eq!(full["tag"], "f-0a1b2c3d");
    assert_eq!(full["host"], "sample-work");
    assert_eq!(full["deadline"], "2024-12-05T12:15:00Z");
    assert_eq!(full["choices"][0]["id"], "alpha");
    for key in ["devices_may_answer", "you_may_answer", "by_device"] {
        assert!(full.get(key).is_none(), "{key} is not a card's field");
    }
    // Absent fields are omitted, not null.
    let minimal = &frames["minimal"];
    for key in ["detail", "host", "deadline", "agent_class", "stays_on_host"] {
        assert!(minimal.get(key).is_none(), "{key} on a minimal card");
    }

    // And both decode back to what was written.
    for name in ["full", "minimal"] {
        let back: ServerMsg = serde_json::from_value(frames[name].clone()).unwrap();
        assert_eq!(serde_json::to_value(&back).unwrap(), frames[name], "{name}");
    }
    // A card a phone has no field for yet decodes (unknown keys are ignored).
    let mut future = frames["full"].clone();
    future["a_field_from_the_future"] = json!(true);
    assert!(serde_json::from_value::<ServerMsg>(future).is_ok());
}
