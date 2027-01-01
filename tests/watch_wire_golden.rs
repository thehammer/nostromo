//! The wire of the Apple Watch pairing and snapshot as committed fixtures, built
//! from the real serialiser with fixed values (no live data): the Swift side
//! (the phone's pairing request and the watch's HTTP client) decodes and
//! produces the same bytes.
//!
//! * `tests/fixtures/act/pair_watch_signed_bytes.json`: the bytes a phone signs
//!   for `device_act_pair_watch`, from the contract written out independently
//!   of the daemon (`tests/act_wire_golden.rs` lists the file so a stale one in
//!   that directory is caught);
//! * `tests/fixtures/watch/*.json`: the `device_act_pair_watch` frame, the
//!   `device_watch_pairing` answer, a refusal, the HTTP pair answer, and a
//!   snapshot answer carrying one frame of every type on the watch list.
//!
//! Regenerate with `UPDATE_GOLDEN=1 cargo test --test watch_wire_golden` and
//! review the diff. No activity kind or reason was added by the watch: the
//! `activity-vocabulary.json` fixture is untouched (and pinned by
//! `tests/act_wire_golden.rs`).

#![recursion_limit = "512"]

use std::path::PathBuf;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use nostromo::ipc::act::proof::action_bytes;
use nostromo::ipc::act::rules::body_sha256;
use nostromo::ipc::act::{ActProof, ActRefusal, ActState, PAIR_WATCH_WORD};
use nostromo::ipc::protocol::{ClientMsg, ServerMsg};
use nostromo::ipc::watch_http::{WATCH_ACT_VERBS, WATCH_ATTACH_FRAMES, WATCH_SNAPSHOT_FRAMES};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

const ACT_FILES: &[&str] = &["pair_watch_signed_bytes.json"];

const WATCH_FILES: &[&str] = &[
    "client-device-act-pair-watch.json",
    "server-device-watch-pairing.json",
    "server-device-act-result-pair-watch-refused.json",
    "http-pair-response.json",
    "http-snapshot-response.json",
    "http-attach-response.json",
    "http-act-response.json",
];

fn act_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/act")
}

fn watch_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/watch")
}

fn updating() -> bool {
    std::env::var("UPDATE_GOLDEN").as_deref() == Ok("1")
}

fn check<T: serde::Serialize>(dir: PathBuf, name: &str, value: &T) {
    let mut want = serde_json::to_string_pretty(value).expect("serialise");
    want.push('\n');
    if updating() {
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(name), &want).unwrap_or_else(|e| panic!("write {name}: {e}"));
        return;
    }
    let have = std::fs::read_to_string(dir.join(name)).unwrap_or_else(|e| {
        panic!("{name} is missing ({e}); generate it with UPDATE_GOLDEN=1 cargo test --test watch_wire_golden")
    });
    assert!(
        have == want,
        "{name} no longer matches what the daemon produces. If the wire change is intended, \
         regenerate with UPDATE_GOLDEN=1 cargo test --test watch_wire_golden and check the \
         Swift fixture tests still pass.\n--- committed:\n{have}\n--- produced:\n{want}"
    );
}

fn committed(dir: PathBuf, name: &str) -> Value {
    serde_json::from_str(&std::fs::read_to_string(dir.join(name)).unwrap_or_else(|e| {
        panic!("{name} is missing ({e}); generate it with UPDATE_GOLDEN=1 cargo test --test watch_wire_golden")
    }))
    .unwrap()
}

// ── fixed values ──────────────────────────────────────────────────────────────

const DEVICE: &str = "dev-golden";
const ACTION_ID: &str = "3f1c2a3e-8b4d-4e5f-9a6b-7c8d9e0f1a2b";
const CREATED_AT_MS: u64 = 1_733_400_001_000;
/// 16 bytes, base64url: the smallest nonce a phone sends.
const NONCE: &str = "AAECAwQFBgcICQoLDA0ODw";
const PLACEHOLDER_SIG: &str = "MEUCIQDplaceholdersignaturefordecodingtestsonlyAiBwcGxhY2Vob2xkZXI";

fn proof() -> ActProof {
    ActProof {
        action_id: ACTION_ID.into(),
        created_at_ms: CREATED_AT_MS,
        // A placeholder: a fresh ECDSA signature differs every time.
        sig: PLACEHOLDER_SIG.into(),
    }
}

// ── the signed bytes ──────────────────────────────────────────────────────────

#[test]
fn the_pair_watch_kind_word_is_pair_watch_and_the_signed_bytes_are_committed() {
    assert_eq!(PAIR_WATCH_WORD, "pair_watch");
    let body_hash = body_sha256(NONCE.as_bytes());
    // The contract's bytes, written out here and not asked of the daemon:
    // host and tag are empty, the body is the nonce string itself.
    let by_hand = format!(
        "nostromo-act/1\npair_watch\n{DEVICE}\n\n\n{ACTION_ID}\n{CREATED_AT_MS}\n{}",
        URL_SAFE_NO_PAD.encode(Sha256::digest(NONCE.as_bytes()))
    );
    let bytes = action_bytes(
        PAIR_WATCH_WORD,
        DEVICE,
        "",
        "",
        ACTION_ID,
        CREATED_AT_MS,
        &body_hash,
    )
    .unwrap();
    assert_eq!(String::from_utf8(bytes.clone()).unwrap(), by_hand);
    assert_eq!(by_hand.lines().count(), 8, "eight lines, two of them empty");
    check(
        act_dir(),
        "pair_watch_signed_bytes.json",
        &json!({
            "kind": "pair_watch", "device_id": DEVICE, "host": "", "tag": "",
            "action_id": ACTION_ID, "created_at_ms": CREATED_AT_MS,
            "nonce": NONCE,
            "body": NONCE,
            "body_sha256": body_hash,
            "bytes_b64": URL_SAFE_NO_PAD.encode(&bytes),
        }),
    );
}

// ── the frames ────────────────────────────────────────────────────────────────

#[test]
fn the_pair_watch_verb_the_code_and_a_refusal_are_committed_and_decode() {
    let verb = ClientMsg::DeviceActPairWatch {
        nonce: NONCE.into(),
        proof: proof(),
    };
    check(watch_dir(), "client-device-act-pair-watch.json", &verb);
    let wire = committed(watch_dir(), "client-device-act-pair-watch.json");
    assert_eq!(wire["type"], "device_act_pair_watch");
    assert_eq!(wire["nonce"], NONCE);
    assert_eq!(wire["proof"]["action_id"], ACTION_ID);
    assert!(matches!(
        serde_json::from_value::<ClientMsg>(wire).unwrap(),
        ClientMsg::DeviceActPairWatch { .. }
    ));

    let pairing = ServerMsg::DeviceWatchPairing {
        request_id: ACTION_ID.into(),
        code: "483920".into(),
        expires_at_ms: 1_733_400_301_000,
        addresses: vec![
            "tokyo.example".into(),
            "192.168.1.20".into(),
            "fd00::5".into(),
        ],
        port: 47101,
        pin: None,
    };
    check(watch_dir(), "server-device-watch-pairing.json", &pairing);
    let wire = committed(watch_dir(), "server-device-watch-pairing.json");
    assert_eq!(wire["type"], "device_watch_pairing");
    for key in ["request_id", "code", "expires_at_ms", "addresses", "port"] {
        assert!(wire.get(key).is_some(), "{key} is missing");
    }
    assert!(matches!(
        serde_json::from_value::<ServerMsg>(wire).unwrap(),
        ServerMsg::DeviceWatchPairing { port: 47101, .. }
    ));

    let refused = ServerMsg::DeviceActResult {
        action_id: ACTION_ID.into(),
        host: String::new(),
        state: ActState::Refused,
        reason: Some(ActRefusal::NotAct),
        at_ms: 1_733_400_002_000,
        server_time_ms: 1_733_400_002_000,
        by: None,
        choice: None,
        revision: None,
        run_id: None,
        tag: None,
    };
    check(
        watch_dir(),
        "server-device-act-result-pair-watch-refused.json",
        &refused,
    );
    let wire = committed(
        watch_dir(),
        "server-device-act-result-pair-watch-refused.json",
    );
    assert_eq!(wire["state"], "refused");
    assert_eq!(wire["reason"], "not_act");
}

#[test]
fn the_refusal_reasons_of_the_pair_verb_keep_their_words() {
    for (reason, word) in [
        (ActRefusal::NotAct, "not_act"),
        (ActRefusal::Revoked, "revoked"),
        (ActRefusal::BadProof, "bad_proof"),
        (ActRefusal::Expired, "expired"),
        (ActRefusal::ClockSkew, "clock_skew"),
        (ActRefusal::RateLimited, "rate_limited"),
        (ActRefusal::Malformed, "malformed"),
    ] {
        assert_eq!(serde_json::to_value(reason).unwrap(), json!(word));
    }
}

// ── the HTTP answers ──────────────────────────────────────────────────────────

#[test]
fn the_http_pair_answer_is_committed_with_the_token_in_it_once() {
    // What `POST /v1/watch/pair` answers with, with fixed values: the token
    // appears in this one response and nowhere else.
    let answer = json!({
        "device_id": "dev_0123456789ab",
        "token": "TOKEN-PLACEHOLDER-NOT-A-CREDENTIAL",
        "primary": {
            "name": "Tokyo",
            "port": 47101,
            "addresses": ["tokyo.example", "192.168.1.20"],
        },
    });
    check(watch_dir(), "http-pair-response.json", &answer);
}

fn frame(v: Value) -> ServerMsg {
    serde_json::from_value(v).expect("a ServerMsg")
}

/// One frame of every type on the watch list, with fixed values.
fn snapshot_frames() -> Vec<ServerMsg> {
    vec![
        frame(json!({
            "type": "mother_jobs", "host": "kobe",
            "jobs": [{"id": "job-1", "state": "awaiting", "title": "Port the importer",
                      "current_activity": "waiting on you"}],
        })),
        frame(json!({
            "type": "session_list_resp",
            "sessions": [{"tag": "cody-1", "agent_name": "cody", "view_name": "Cody",
                          "alive": true, "remote_control": false, "state": "awaiting_permission"}],
        })),
        frame(json!({
            "type": "focus_list_resp",
            "focuses": [{"tag": "cody-1", "display_name": "Cody", "agent_name": "cody",
                         "is_built_in": false, "label": "PORT-12"}],
        })),
        frame(json!({
            "type": "focus_registry_updated", "host": "kobe",
            "focuses": [{"tag": "cody-2", "display_name": "Cody", "agent_name": "cody",
                         "is_built_in": false}],
        })),
        frame(json!({
            "type": "approval_pending", "tag": "cody-1", "count": 2, "host": "kobe",
        })),
        frame(json!({
            "type": "decision_request", "tag": "cody-2", "request_id": "req-1",
            "prompt": "Which database?", "host": "kobe",
            "choices": [{"id": "a", "label": "Postgres"}, {"id": "b", "label": "SQLite"}],
        })),
        frame(json!({
            "type": "decision_resolved", "tag": "cody-2", "request_id": "req-0",
            "resolution": "answered", "choice_id": "a", "host": "kobe",
        })),
        frame(json!({
            "type": "hosts",
            "hosts": [{"name": "kobe", "egress": "personal",
                       "connected_since": "2026-11-23T12:00:00Z",
                       "last_seen": "2026-11-23T12:05:00Z"}],
        })),
        // The watch's own Act grant: where it stands, and the raise it may confirm.
        frame(json!({
            "type": "device_act_state", "tier": "act", "key_id": "Zm9vYmFyYmF6cXV4",
            "hosts_accepted": ["kobe"], "server_time_ms": 1_733_400_001_000u64,
        })),
        frame(json!({
            "type": "device_act_offer", "grant_id": "grant-0000000000000000",
            "challenge": "challenge-000000000000000000000000000000000",
            "expires_at": "2026-11-30T12:10:00Z",
        })),
        // "Waiting on you", computed for the watch: last, exactly once.
        frame(json!({
            "type": "push_waiting", "badge": 2,
            "items": [
                {"item_ref": "0123456789abcdef", "kind": "approval", "host": "kobe",
                 "may_answer": true, "agent_class": "claudia", "tag": "cody-1",
                 "since": "2026-12-14T10:00:00Z"},
                {"item_ref": "fedcba9876543210", "kind": "decision", "host": "kobe",
                 "may_answer": true, "agent_class": "claudia", "request_id": "req-1",
                 "since": "2026-12-14T10:01:00Z"},
            ],
        })),
    ]
}

#[test]
fn the_snapshot_answer_is_committed_with_a_frame_of_every_listed_type() {
    let frames = snapshot_frames();
    let answer = json!({
        "v": 1,
        "as_of_ms": 1_733_400_001_000u64,
        "features": ["ws", "pair", "devices"],
        "addresses": ["tokyo.example", "192.168.1.20"],
        "frames": frames,
    });
    check(watch_dir(), "http-snapshot-response.json", &answer);

    let wire = committed(watch_dir(), "http-snapshot-response.json");
    assert_eq!(wire["v"], 1);
    let mut seen: Vec<String> = Vec::new();
    for f in wire["frames"].as_array().unwrap() {
        let ty = f["type"].as_str().unwrap().to_string();
        assert!(
            WATCH_SNAPSHOT_FRAMES.contains(&ty.as_str()),
            "{ty} is not on the watch list"
        );
        // The Swift client decodes each frame as the daemon's own type.
        let decoded: ServerMsg = serde_json::from_value(f.clone())
            .unwrap_or_else(|e| panic!("{ty} does not decode: {e}"));
        assert_eq!(
            &serde_json::to_value(&decoded).unwrap(),
            f,
            "{ty} does not round-trip"
        );
        seen.push(ty);
    }
    for listed in WATCH_SNAPSHOT_FRAMES {
        assert!(
            seen.iter().any(|t| t == listed),
            "the committed snapshot has no {listed}"
        );
    }
    // `push_waiting` is exactly one, and last.
    assert_eq!(seen.iter().filter(|t| *t == "push_waiting").count(), 1);
    assert_eq!(seen.last().map(String::as_str), Some("push_waiting"));
}

/// What a watch's attach carries for a held request on a Mac: the focus's gate,
/// the card as a phone is given it, and the stall for the same request.
fn attach_frames() -> Vec<ServerMsg> {
    vec![
        frame(json!({
            "type": "session_device_gate", "tag": "cody-1", "host": "kobe",
            "open": true, "approvals": "open",
        })),
        frame(json!({
            "type": "session_approval_card", "tag": "cody-1", "host": "kobe",
            "card": {
                "card_id": "G5X3W8X4UJph3MYy9hcCffQ4X15WKTlA7eq5Llb_vkc",
                "stall_id": "G5X3W8X4UJph3MYy",
                "nonce": "AAECAwQFBgcICQoLDA0ODw",
                "card_digest": "6NXjSPaS0aE4SuoZtZCJ0gQ6hCM6xiV_emjjUgPnRVE",
                "agent": {"name": "Cody"},
                "tool_name": "Bash", "display_name": "Bash", "tool_kind": "bash",
                "mcp": null,
                "display": {
                    "lines": [{"number": 1, "kind": "command",
                               "segments": [{"text": "ls -la", "kind": "plain"}]}],
                    "command_count": 1, "invisible_count": 0, "non_ascii_count": 0,
                    "unparsed": false,
                },
                "text_omitted": false, "extras": [],
                "cwd": "/Users/rivera/Code/blog",
                "reason_kind": "ask_rule", "description": "List the files",
                "preview": null,
                "created_at_ms": 1_733_400_000_000u64,
                "deadline_at_ms": 1_733_400_900_000u64,
                "deny_only": null,
            },
        })),
        frame(json!({
            "type": "session_approval_stall", "tag": "cody-1", "host": "kobe",
            "stall_id": "G5X3W8X4UJph3MYy", "tool": "Bash", "target": "ls -la",
            "state": "waiting",
        })),
    ]
}

#[test]
fn the_attach_answer_is_committed_with_a_gate_a_card_and_a_stall_and_only_listed_frames() {
    let answer = json!({
        "v": 1,
        "as_of_ms": 1_733_400_001_000u64,
        "complete": true,
        "frames": attach_frames(),
    });
    check(watch_dir(), "http-attach-response.json", &answer);

    let wire = committed(watch_dir(), "http-attach-response.json");
    assert_eq!(wire["v"], 1);
    assert_eq!(wire["complete"], true);
    let mut seen: Vec<String> = Vec::new();
    for f in wire["frames"].as_array().unwrap() {
        let ty = f["type"].as_str().unwrap().to_string();
        assert!(
            WATCH_ATTACH_FRAMES.contains(&ty.as_str()),
            "{ty} is not on the attach list"
        );
        // The Swift client decodes each frame as the daemon's own type, and the
        // frame is the one a phone's attach is given.
        let decoded: ServerMsg = serde_json::from_value(f.clone())
            .unwrap_or_else(|e| panic!("{ty} does not decode: {e}"));
        assert_eq!(
            &serde_json::to_value(&decoded).unwrap(),
            f,
            "{ty} does not round-trip"
        );
        assert_eq!(f["host"], "kobe", "{ty}: addressed to the satellite");
        seen.push(ty);
    }
    for needed in [
        "session_device_gate",
        "session_approval_card",
        "session_approval_stall",
    ] {
        assert!(seen.iter().any(|t| t == needed), "no {needed} in {seen:?}");
    }
}

#[test]
fn the_act_answer_is_committed_with_the_result_the_watch_waits_for_and_pending_false() {
    let result = ServerMsg::DeviceActResult {
        action_id: ACTION_ID.into(),
        host: "kobe".into(),
        state: ActState::Answered,
        reason: None,
        at_ms: 1_733_400_002_000,
        server_time_ms: 1_733_400_002_000,
        by: Some("Apple Watch".into()),
        choice: Some("allow_once".into()),
        revision: None,
        run_id: None,
        tag: None,
    };
    let answer = json!({
        "v": 1,
        "as_of_ms": 1_733_400_002_000u64,
        "frames": [result],
        "pending": false,
    });
    check(watch_dir(), "http-act-response.json", &answer);

    let wire = committed(watch_dir(), "http-act-response.json");
    assert_eq!(wire["v"], 1);
    assert_eq!(wire["pending"], false);
    let frames = wire["frames"].as_array().unwrap();
    assert_eq!(frames.len(), 1);
    for f in frames {
        let ty = f["type"].as_str().unwrap();
        assert!(
            ["device_act_state", "device_act_result", "error"].contains(&ty),
            "{ty} is not a frame an act is answered with"
        );
        let decoded: ServerMsg = serde_json::from_value(f.clone()).unwrap();
        assert_eq!(&serde_json::to_value(&decoded).unwrap(), f);
    }
    assert_eq!(frames[0]["action_id"], ACTION_ID);
    assert_eq!(frames[0]["state"], "answered");
    assert_eq!(frames[0]["by"], "Apple Watch");
    assert_eq!(frames[0]["choice"], "allow_once");
}

#[test]
fn every_act_verb_a_watch_may_send_decodes_as_the_daemons_own_client_message() {
    let proof =
        json!({"action_id": ACTION_ID, "created_at_ms": CREATED_AT_MS, "sig": PLACEHOLDER_SIG});
    let bodies = [
        json!({"type": "device_act_confirm", "grant_id": "grant-0000000000000000",
               "public_key": "BAAA", "signature": PLACEHOLDER_SIG}),
        json!({"type": "device_act_status", "host": "kobe", "action_ids": [ACTION_ID]}),
        json!({"type": "device_act_approve", "host": "kobe", "tag": "cody-1",
               "card_id": "G5X3W8X4UJph3MYy9hcCffQ4X15WKTlA7eq5Llb_vkc",
               "card_digest": "6NXjSPaS0aE4SuoZtZCJ0gQ6hCM6xiV_emjjUgPnRVE",
               "nonce": NONCE, "answer": "allow_once", "proof": proof}),
        json!({"type": "device_act_answer", "host": "kobe", "tag": "cody-1",
               "tool_use_id": "toolu_1", "turn_id": "t1", "block_index": 0, "option_index": 1,
               "option_label": "Postgres", "proof": proof}),
    ];
    let mut types: Vec<String> = Vec::new();
    for body in bodies {
        let msg: ClientMsg = serde_json::from_value(body.clone())
            .unwrap_or_else(|e| panic!("{body} does not decode: {e}"));
        let back = serde_json::to_value(&msg).unwrap();
        assert_eq!(back["type"], body["type"]);
        types.push(body["type"].as_str().unwrap().to_string());
    }
    types.sort();
    let mut listed: Vec<String> = WATCH_ACT_VERBS.iter().map(|v| v.to_string()).collect();
    listed.sort();
    assert_eq!(
        types, listed,
        "the verbs decoded here are the verbs the watch may send"
    );
}

// ── no stray files ────────────────────────────────────────────────────────────

#[test]
fn the_watch_fixture_directory_holds_exactly_the_files_built_here() {
    let mut want: Vec<String> = WATCH_FILES.iter().map(|s| s.to_string()).collect();
    want.sort();
    let mut have: Vec<String> = std::fs::read_dir(watch_dir())
        .expect("tests/fixtures/watch")
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    have.sort();
    assert_eq!(have, want, "a stale or unlisted fixture");
    for name in ACT_FILES {
        assert!(act_dir().join(name).is_file(), "{name} is missing");
    }
}

#[test]
fn no_watch_fixture_holds_a_real_credential_or_a_private_key() {
    for name in WATCH_FILES {
        let text = std::fs::read_to_string(watch_dir().join(name)).unwrap();
        let lower = text.to_lowercase();
        assert!(
            !lower.contains("private") && !lower.contains("secret"),
            "{name}"
        );
    }
}
