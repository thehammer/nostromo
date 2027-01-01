//! The wire of device approvals as committed fixtures, built from the real
//! serialiser: `tests/fixtures/act/*` (the card digest vectors, the approve verb
//! and its signed bytes, the card, the approvals gate, the switch and the new
//! result and resolution frames). Parts 1b (Mac) and 1c (phone) decode these in
//! their Swift tests, so the card's digest is checked here against the bytes
//! the contract names, written out independently of the daemon.
//!
//! Regenerate with `UPDATE_GOLDEN=1 cargo test --test act_approvals_golden`.

use std::path::PathBuf;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use nostromo::approvals::device::{
    card_for, card_id, digest_bytes, line_orig, ApprovalsGate, DenyOnly, DeviceApprovalCardWire,
};
use nostromo::approvals::display::ApprovalDisplay;
use nostromo::approvals::request::ToolKind;
use nostromo::approvals::wire::ApprovalRequestWire;
use nostromo::ipc::act::proof::action_bytes;
use nostromo::ipc::act::rules::body_sha256;
use nostromo::ipc::act::{ActProof, ActRefusal, ActState};
use nostromo::ipc::devices::DeviceKind;
use nostromo::ipc::protocol::{ClientMsg, DeviceApprovalsError, DeviceApproveAnswer, ServerMsg};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

/// The files this test commits (`tests/act_wire_golden.rs` lists them too, so a
/// stale file in the directory is caught).
const FILES: &[&str] = &[
    "approval-card-digest-plain-bash.json",
    "approval-card-digest-heredoc.json",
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
        panic!("{name} is missing ({e}); generate it with UPDATE_GOLDEN=1 cargo test --test act_approvals_golden")
    });
    assert!(
        have == want,
        "{name} no longer matches what the daemon produces. If the wire change is intended, \
         regenerate with UPDATE_GOLDEN=1 and check the Swift fixture tests still pass.\n\
         --- committed:\n{have}\n--- produced:\n{want}"
    );
}

const NONCE: &str = "AAECAwQFBgcICQoLDA0ODw";

fn wire(request_id: &str, tool: &str, input: Value) -> ApprovalRequestWire {
    let kind = ToolKind::of(tool);
    let mut w: ApprovalRequestWire = serde_json::from_value(json!({
        "request_id": request_id,
        "tag": "cody-1",
        "tool_use_id": "toolu_golden",
        "agent": { "name": "Cody" },
        "tool_name": tool,
        "display_name": tool,
        "tool_kind": kind,
        "input": input,
        "display": ApprovalDisplay::build(kind, &input),
        "cwd": "/Users/rivera/Code/blog",
        "reason": { "kind": "ask_rule", "text": "your rule `Bash(ls:*)` in `~/.claude/settings.json`",
                    "rule": { "rule": "Bash(ls:*)", "source_path": "~/.claude/settings.json", "found_by": "nostromo" } },
        "flags": { "default_to_no": false, "suppress_always_allow_rule": false,
                   "requires_user_interaction": false, "classifier_approvable": false },
        "description": "List the files",
        "options": ["allow_once", "deny", "deny_and_stop", "deny_with_note"],
        "created_at_ms": 1_733_400_000_000u64,
        "deadline_at_ms": 1_733_400_900_000u64
    }))
    .unwrap();
    w.device_nonce = nostromo::approvals::wire::DeviceNonce::new(NONCE);
    w
}

fn vector(name: &str, w: &ApprovalRequestWire) {
    let card = card_for(DeviceKind::Iphone, w);
    let bytes = digest_bytes(
        &card.card_id,
        &card.nonce,
        card.created_at_ms,
        &card.tool_name,
        card.cwd.as_deref(),
        card.text_omitted,
        &card.display,
        &card.extras,
    );
    // The digest, recomputed here from the contract's own words.
    assert_eq!(
        card.card_digest,
        URL_SAFE_NO_PAD.encode(Sha256::digest(&bytes))
    );
    check(
        name,
        &json!({
            "card": card,
            "bytes_b64": URL_SAFE_NO_PAD.encode(&bytes),
            "digest": card.card_digest,
        }),
    );
}

fn plain_card() -> DeviceApprovalCardWire {
    card_for(
        DeviceKind::Iphone,
        &wire("req-golden-plain", "Bash", json!({ "command": "ls -la" })),
    )
}

#[test]
fn the_card_digest_vectors_match_the_contract() {
    vector(
        "approval-card-digest-plain-bash.json",
        &wire("req-golden-plain", "Bash", json!({ "command": "ls -la" })),
    );
    vector(
        "approval-card-digest-heredoc.json",
        &wire(
            "req-golden-heredoc",
            "Bash",
            json!({ "command": "cat <<'EOF' > notes.txt\nhello\nEOF\nls && pwd" }),
        ),
    );
    vector(
        "approval-card-digest-bash-extras.json",
        &wire(
            "req-golden-extras",
            "Bash",
            json!({ "command": "npm test", "timeout": 120000, "run_in_background": true }),
        ),
    );
    vector(
        "approval-card-digest-edit.json",
        &wire(
            "req-golden-edit",
            "Edit",
            json!({ "file_path": "/Users/rivera/Code/blog/a.txt", "old_string": "one\ntwo", "new_string": "one\nthree" }),
        ),
    );
    vector(
        "approval-card-digest-rlo.json",
        &wire(
            "req-golden-rlo",
            "Bash",
            json!({ "command": "echo a\u{202E}b" }),
        ),
    );
    vector(
        "approval-card-digest-non-ascii.json",
        &wire(
            "req-golden-non-ascii",
            "Bash",
            json!({ "command": "echo héllo wörld 🙂" }),
        ),
    );
    vector(
        "approval-card-digest-text-omitted.json",
        &wire(
            "req-golden-omitted",
            "Bash",
            json!({ "command": format!("echo {}", "a".repeat(5_000)) }),
        ),
    );
    vector(
        "approval-card-digest-protected-target.json",
        &wire(
            "req-golden-protected",
            "Bash",
            json!({ "command": "git check-ignore -v .claude/plans/x.md" }),
        ),
    );
}

#[test]
fn the_digest_vectors_cover_a_cont_line_an_invisible_character_and_an_omitted_text() {
    let heredoc = card_for(
        DeviceKind::Iphone,
        &wire(
            "req-golden-heredoc",
            "Bash",
            json!({ "command": "cat <<'EOF' > notes.txt\nhello\nEOF\nls && pwd" }),
        ),
    );
    assert!(heredoc.display.lines.iter().any(|l| l.cont));
    let rlo = card_for(
        DeviceKind::Iphone,
        &wire(
            "req-golden-rlo",
            "Bash",
            json!({ "command": "echo a\u{202E}b" }),
        ),
    );
    assert_eq!(rlo.deny_only, Some(DenyOnly::HiddenCharacters));
    let bytes = String::from_utf8(digest_bytes(
        &rlo.card_id,
        &rlo.nonce,
        rlo.created_at_ms,
        &rlo.tool_name,
        rlo.cwd.as_deref(),
        rlo.text_omitted,
        &rlo.display,
        &rlo.extras,
    ))
    .unwrap();
    // The invisible character is back as its code point, byte length counted.
    assert!(
        bytes.contains("command\t0\t10:echo a\u{202E}b\n"),
        "{bytes:?}"
    );
}

#[test]
fn the_approve_verb_and_its_signed_bytes_are_committed() {
    let card = plain_card();
    let (device_id, host, tag) = ("dev-golden", "kobe", "cody-1");
    let action_id = "6f1c2a3e-8b4d-4e5f-9a6b-7c8d9e0f1a2b";
    let created = 1_733_400_001_000u64;
    let body = format!(
        "{}\n{}\n{}\n{}",
        card.card_id, card.card_digest, "allow_once", card.nonce
    );
    let body_hash = body_sha256(body.as_bytes());
    let bytes = action_bytes(
        "approve", device_id, host, tag, action_id, created, &body_hash,
    )
    .unwrap();
    check(
        "approve-signed-bytes.json",
        &json!({
            "kind": "approve", "device_id": device_id, "host": host, "tag": tag,
            "action_id": action_id, "created_at_ms": created,
            "card_id": card.card_id, "card_digest": card.card_digest,
            "answer": "allow_once", "nonce": card.nonce,
            "body": body,
            "bytes_b64": URL_SAFE_NO_PAD.encode(&bytes),
            "body_sha256": body_hash,
        }),
    );
    let msg = ClientMsg::DeviceActApprove {
        host: host.into(),
        tag: tag.into(),
        card_id: card.card_id.clone(),
        card_digest: card.card_digest.clone(),
        nonce: card.nonce.clone(),
        answer: DeviceApproveAnswer::AllowOnce,
        proof: ActProof {
            action_id: action_id.into(),
            created_at_ms: created,
            // A placeholder: a fresh ECDSA signature differs every time.
            sig: "MEUCIQDplaceholdersignaturefordecodingtestsonlyAiBwcGxhY2Vob2xkZXI".into(),
        },
    };
    check("client-device-act-approve.json", &msg);
    // Every answer but the two is refused by the shape check: it decodes `unknown`.
    let other: ClientMsg = serde_json::from_value(json!({
        "type": "device_act_approve", "host": host, "tag": tag,
        "card_id": card.card_id, "card_digest": card.card_digest, "nonce": card.nonce,
        "answer": "allow_session",
        "proof": { "action_id": action_id, "created_at_ms": created, "sig": "x" }
    }))
    .unwrap();
    assert!(matches!(
        other,
        ClientMsg::DeviceActApprove {
            answer: DeviceApproveAnswer::Unknown,
            ..
        }
    ));
}

#[test]
fn the_card_the_gate_the_switch_and_the_results_are_committed() {
    let card = plain_card();
    assert_eq!(card.card_id, card_id("req-golden-plain"));
    check(
        "server-session-approval-card.json",
        &ServerMsg::SessionApprovalCard {
            tag: "cody-1".into(),
            host: Some("kobe".into()),
            card,
        },
    );
    check(
        "server-session-device-gate-approvals.json",
        &json!([
            ServerMsg::SessionDeviceGate {
                tag: "cody-1".into(),
                host: Some("kobe".into()),
                open: true,
                approvals: Some(ApprovalsGate::Open),
                images: None,
            },
            ServerMsg::SessionDeviceGate {
                tag: "cody-1".into(),
                host: Some("kobe".into()),
                open: true,
                approvals: Some(ApprovalsGate::SwitchedOff),
                images: None,
            },
            ServerMsg::SessionDeviceGate {
                tag: "cody-1".into(),
                host: Some("kobe".into()),
                open: true,
                approvals: Some(ApprovalsGate::NotAccepted),
                images: None,
            },
            ServerMsg::SessionDeviceGate {
                tag: "cody-1".into(),
                host: Some("kobe".into()),
                open: false,
                approvals: Some(ApprovalsGate::FocusClosed),
                images: None,
            },
            // An attach that did not ask for cards: no `approvals` at all.
            ServerMsg::SessionDeviceGate {
                tag: "cody-1".into(),
                host: Some("kobe".into()),
                open: true,
                approvals: None,
                images: None,
            },
        ]),
    );
    check(
        "server-device-approvals-state.json",
        &json!([
            ServerMsg::DeviceApprovalsState {
                request_id: Some("req-1".into()),
                enabled: Some(true),
                error: None,
            },
            ServerMsg::DeviceApprovalsState {
                request_id: None,
                enabled: Some(false),
                error: None,
            },
            ServerMsg::DeviceApprovalsState {
                request_id: Some("req-2".into()),
                enabled: None,
                error: Some(DeviceApprovalsError::NotOperatorApp),
            },
            ServerMsg::DeviceApprovalsState {
                request_id: Some("req-3".into()),
                enabled: Some(false),
                error: Some(DeviceApprovalsError::SaveFailed),
            },
        ]),
    );
    check(
        "client-device-approvals-set.json",
        &json!([
            ClientMsg::DeviceApprovalsSet {
                request_id: "req-1".into(),
                enabled: true,
                operator_nonce: Some("nonce-1".into()),
            },
            ClientMsg::DeviceApprovalsGet {
                request_id: "req-2".into(),
            },
        ]),
    );
    let result =
        |state: ActState, reason: Option<ActRefusal>, by: Option<&str>, choice: Option<&str>| {
            ServerMsg::DeviceActResult {
                action_id: "6f1c2a3e-8b4d-4e5f-9a6b-7c8d9e0f1a2b".into(),
                host: "kobe".into(),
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
        "server-device-act-result-approve.json",
        &json!({
            "answered": result(ActState::Answered, None, Some("Rivera iPhone"), Some("allow_once")),
            "answered_elsewhere_by_the_mac": result(ActState::AnsweredElsewhere, None, Some("kobe"), Some("deny")),
            "answered_elsewhere_by_a_device": result(ActState::AnsweredElsewhere, None, Some("Second iPad"), Some("allow_once")),
            "approvals_off": refused(ActRefusal::ApprovalsOff),
            "request_changed": refused(ActRefusal::RequestChanged),
            "timed_out": refused(ActRefusal::TimedOut),
            "deny_only": refused(ActRefusal::DenyOnly),
            "not_pending": refused(ActRefusal::NotPending),
        }),
    );
    check(
        "server-approval-resolved-by-device.json",
        &json!([
            ServerMsg::ApprovalResolved {
                tag: "cody-1".into(),
                request_id: "req-golden-plain".into(),
                outcome: "allowed_once".into(),
                by_window: None,
                at_ms: 1_733_400_002_000,
                tool_use_id: Some("toolu_golden".into()),
                by_device: Some("Rivera iPhone".into()),
            },
            ServerMsg::ApprovalResolved {
                tag: "cody-1".into(),
                request_id: "req-golden-plain".into(),
                outcome: "denied".into(),
                by_window: None,
                at_ms: 1_733_400_002_000,
                tool_use_id: Some("toolu_golden".into()),
                by_device: Some("Rivera iPhone".into()),
            },
        ]),
    );
}

#[test]
fn every_new_enum_decodes_a_value_it_does_not_know() {
    let unknown: nostromo::approvals::device::ApprovalsGate =
        serde_json::from_value(json!("a_gate_from_the_future")).unwrap();
    assert_eq!(unknown, ApprovalsGate::Unknown);
    let deny: DenyOnly = serde_json::from_value(json!("a_reason_from_the_future")).unwrap();
    assert_eq!(deny, DenyOnly::Unknown);
    let refusal: ActRefusal = serde_json::from_value(json!("a_refusal_from_the_future")).unwrap();
    assert_eq!(refusal, ActRefusal::Unknown);
    let err: DeviceApprovalsError = serde_json::from_value(json!("from_the_future")).unwrap();
    assert_eq!(err, DeviceApprovalsError::Unknown);
    let reason: nostromo::approvals::device::CardReasonKind =
        serde_json::from_value(json!("from_the_future")).unwrap();
    assert_eq!(reason, nostromo::approvals::device::CardReasonKind::Unknown);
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

// ── the watch ────────────────────────────────────────────────────────────────

/// A command of exactly `n` Unicode scalars, on one line.
fn command_of(n: usize) -> String {
    format!("echo {}", "a".repeat(n - "echo ".len()))
}

/// What a watch signs for, as the wrist rule counts it.
fn signed_scalars(card: &DeviceApprovalCardWire) -> usize {
    let lines: usize = card
        .display
        .lines
        .iter()
        .map(|l| line_orig(l).chars().count())
        .sum();
    let extras: usize = card
        .extras
        .iter()
        .map(|e| e.name.chars().count() + e.value.chars().count())
        .sum();
    lines + card.cwd.as_deref().map_or(0, |c| c.chars().count()) + extras
}

/// A request for a 120-scalar command whose lines, cwd and one `k` extra sum to `total`.
fn signed_total_wire(id: &str, total: usize) -> ApprovalRequestWire {
    let base = card_for(
        DeviceKind::Watch,
        &wire(id, "Bash", json!({ "command": command_of(120) })),
    );
    let spare = total - signed_scalars(&base);
    wire(
        id,
        "Bash",
        json!({ "command": command_of(120), "k": "a".repeat(spare - 1) }),
    )
}

fn watch_card(w: &ApprovalRequestWire) -> DeviceApprovalCardWire {
    card_for(DeviceKind::Watch, w)
}

#[test]
fn the_wrist_boundary_cards_are_committed() {
    let at_120 = watch_card(&wire(
        "req-golden-watch-120",
        "Bash",
        json!({ "command": command_of(120) }),
    ));
    let over_121 = watch_card(&wire(
        "req-golden-watch-121",
        "Bash",
        json!({ "command": command_of(121) }),
    ));
    let at_280 = watch_card(&signed_total_wire("req-golden-watch-280", 280));
    let over_281 = watch_card(&signed_total_wire("req-golden-watch-281", 281));
    assert_eq!(signed_scalars(&at_280), 280);
    assert_eq!(signed_scalars(&over_281), 281);
    assert_eq!(at_120.deny_only, None);
    assert_eq!(over_121.deny_only, Some(DenyOnly::WristLimit));
    assert_eq!(at_280.deny_only, None);
    assert_eq!(over_281.deny_only, Some(DenyOnly::WristLimit));
    for (name, card) in [
        ("approval-card-watch-120.json", at_120),
        ("approval-card-watch-121.json", over_121),
        ("approval-card-watch-280.json", at_280),
        ("approval-card-watch-281.json", over_281),
    ] {
        assert!(!card.text_omitted, "{name}: the text is sent in full");
        let digest = card.card_digest.clone();
        check(
            name,
            &json!({ "card": card, "deny_only": card.deny_only, "digest": digest }),
        );
    }
}

#[test]
fn a_wrist_limited_card_is_committed_as_the_daemon_sends_it() {
    let card = watch_card(&wire(
        "req-golden-watch-wrist",
        "Bash",
        json!({ "command": "echo one\necho two" }),
    ));
    assert_eq!(card.deny_only, Some(DenyOnly::WristLimit));
    check(
        "server-session-approval-card-watch-wrist-limit.json",
        &ServerMsg::SessionApprovalCard {
            tag: "cody-1".into(),
            host: Some("kobe".into()),
            card,
        },
    );
}

#[test]
fn a_watch_signs_the_approve_verb_in_the_same_bytes_as_a_phone() {
    let card = watch_card(&wire(
        "req-golden-watch-plain",
        "Bash",
        json!({ "command": "ls -la" }),
    ));
    assert_eq!(card.deny_only, None);
    let (device_id, host, tag) = ("dev-golden-watch", "kobe", "cody-1");
    let action_id = "7a2d3b4f-9c5e-4f60-8b7c-8d9e0f1a2b3c";
    let created = 1_733_400_001_000u64;
    let body = format!(
        "{}\n{}\n{}\n{}",
        card.card_id, card.card_digest, "allow_once", card.nonce
    );
    let body_hash = body_sha256(body.as_bytes());
    let bytes = action_bytes(
        "approve", device_id, host, tag, action_id, created, &body_hash,
    )
    .unwrap();
    check(
        "approve-signed-bytes-watch.json",
        &json!({
            "kind": "approve", "device_id": device_id, "host": host, "tag": tag,
            "action_id": action_id, "created_at_ms": created,
            "card_id": card.card_id, "card_digest": card.card_digest,
            "answer": "allow_once", "nonce": card.nonce,
            "body": body,
            "bytes_b64": URL_SAFE_NO_PAD.encode(&bytes),
            "body_sha256": body_hash,
        }),
    );
    check(
        "client-device-act-approve-watch.json",
        &ClientMsg::DeviceActApprove {
            host: host.into(),
            tag: tag.into(),
            card_id: card.card_id.clone(),
            card_digest: card.card_digest.clone(),
            nonce: card.nonce.clone(),
            answer: DeviceApproveAnswer::AllowOnce,
            proof: ActProof {
                action_id: action_id.into(),
                created_at_ms: created,
                sig: "MEUCIQDplaceholdersignaturefordecodingtestsonlyAiBwcGxhY2Vob2xkZXI".into(),
            },
        },
    );
}

#[test]
fn wrist_limit_is_the_word_on_the_wire_and_an_unknown_word_still_decodes_unknown() {
    assert_eq!(
        serde_json::to_value(DenyOnly::WristLimit).unwrap(),
        json!("wrist_limit")
    );
    let known: DenyOnly = serde_json::from_value(json!("wrist_limit")).unwrap();
    assert_eq!(known, DenyOnly::WristLimit);
    let unknown: DenyOnly = serde_json::from_value(json!("a_reason_from_the_future")).unwrap();
    assert_eq!(unknown, DenyOnly::Unknown);
}
