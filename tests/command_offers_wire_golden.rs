//! Golden wire frames for offered commands (Run Command slice 2a).
//!
//! `tests/fixtures/command_offers/*.json` are the exact bytes serde produces
//! for `command_offers`, `command_offers_set_enabled` and a
//! `run_command_start` that names its `source`. The Mac's contract tests
//! decode the same files, so they are never edited by hand after review: after
//! an intended change to the wire shape regenerate them by running this test
//! file in the RWX sandbox with `UPDATE_GOLDEN=1` and review the diff (the
//! Swift side must still decode them).
//!
//! Everything is fixed (timestamps included), so the output is reproducible.

use std::path::PathBuf;

use chrono::{TimeZone, Utc};
use nostromo::ipc::protocol::{
    ClientMsg, CommandOfferWire, OfferState, RunGesture, RunStartSource, ServerMsg,
};
use serde::Serialize;

const OFFER: &str = "3f6c2a1e-5b7d-4c8e-9a0f-1d2e3c4b5a69";
const OTHER_OFFER: &str = "8a9b0c1d-2e3f-4a5b-8c7d-6e5f4a3b2c1d";
const SHA: &str = "4f8b42c22dd3729b519ba6f68d2da7cc5b2d606d05daed5ad5128cc03e6c6358";

fn fixture_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/command_offers")
        .join(name)
}

/// Pretty JSON with a trailing newline: the committed form.
fn rendered<T: Serialize>(msg: &T) -> String {
    let mut text = serde_json::to_string_pretty(msg).expect("serialise");
    text.push('\n');
    text
}

/// Compares `msg`'s rendering with the committed file, or writes the file when
/// `UPDATE_GOLDEN=1`. The file's text.
fn check_golden<T: Serialize>(name: &str, msg: &T) -> String {
    let want = rendered(msg);
    let path = fixture_path(name);
    if std::env::var("UPDATE_GOLDEN").as_deref() == Ok("1") {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, &want).unwrap_or_else(|e| panic!("write {path:?}: {e}"));
        return want;
    }
    let have = std::fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!("{path:?} is missing ({e}); generate it with UPDATE_GOLDEN=1 on this test file")
    });
    assert!(
        have == want,
        "{name} drifted from what serde produces; if the change is intended, regenerate it \
         with UPDATE_GOLDEN=1 and review the diff\n--- file\n{have}\n--- serde\n{want}"
    );
    have
}

fn at(h: u32, m: u32, s: u32) -> chrono::DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 2, h, m, s).unwrap()
}

fn client_frames() -> Vec<(&'static str, ClientMsg)> {
    vec![
        (
            "client-command-offers-set-enabled.json",
            ClientMsg::CommandOffersSetEnabled { enabled: false },
        ),
        (
            "client-run-command-start-offer.json",
            ClientMsg::RunCommandStart {
                client_request_id: "req-offer-1".into(),
                tag: "cody-fixture".into(),
                script: "git status".into(),
                cwd: None,
                gesture: RunGesture::CmdRun,
                source: RunStartSource::Offer {
                    offer_id: OFFER.into(),
                    sha256: SHA.into(),
                },
            },
        ),
        (
            "client-run-command-start-edited.json",
            ClientMsg::RunCommandStart {
                client_request_id: "req-offer-2".into(),
                tag: "cody-fixture".into(),
                script: "git status --short".into(),
                cwd: Some("/Users/example/Code/project".into()),
                gesture: RunGesture::ShiftReview,
                source: RunStartSource::Typed {
                    edited_from_offer: Some(OFFER.into()),
                },
            },
        ),
    ]
}

fn server_frames() -> Vec<(&'static str, ServerMsg)> {
    vec![
        (
            "frame-command-offers-live.json",
            ServerMsg::CommandOffers {
                tag: "cody-fixture".into(),
                offers: vec![CommandOfferWire {
                    offer_id: OFFER.into(),
                    tool_use_id: "toolu_01AbCdEf".into(),
                    command: "git status\n    git log -3".into(),
                    note: Some("what changed".into()),
                    agent: "cody".into(),
                    cwd: "/Users/example/Code/project".into(),
                    offered_at: at(15, 4, 5),
                    runnable_after: at(15, 4, 6),
                    expires_at: at(23, 59, 59),
                    state: OfferState::Live,
                }],
            },
        ),
        (
            "frame-command-offers-not-runnable-here.json",
            ServerMsg::CommandOffers {
                tag: "cody-fixture".into(),
                offers: vec![CommandOfferWire {
                    offer_id: OTHER_OFFER.into(),
                    tool_use_id: "toolu_02GhIjKl".into(),
                    command: "ls -la".into(),
                    note: None,
                    agent: "cody-fixture".into(),
                    cwd: "/Users/example".into(),
                    offered_at: at(15, 4, 5),
                    runnable_after: at(15, 4, 5),
                    expires_at: at(23, 59, 59),
                    state: OfferState::NotRunnableHere,
                }],
            },
        ),
        (
            "frame-command-offers-empty.json",
            ServerMsg::CommandOffers {
                tag: "cody-fixture".into(),
                offers: Vec::new(),
            },
        ),
    ]
}

#[test]
fn the_client_frames_match_their_golden_files_and_decode() {
    for (name, msg) in client_frames() {
        let text = check_golden(name, &msg);
        let back: ClientMsg = serde_json::from_str(&text).expect("decode");
        assert_eq!(rendered(&back), text, "{name} round-trips exactly");
    }
}

#[test]
fn the_server_frames_match_their_golden_files_and_decode() {
    for (name, msg) in server_frames() {
        let text = check_golden(name, &msg);
        let back: ServerMsg = serde_json::from_str(&text).expect("decode");
        assert_eq!(rendered(&back), text, "{name} round-trips exactly");
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["type"], "command_offers", "{name}");
    }
}

#[test]
fn a_start_without_source_is_a_plain_typed_run_and_the_states_are_snake_case() {
    // An app that predates offers sends no `source`: a typed run.
    let old: ClientMsg = serde_json::from_value(serde_json::json!({
        "type": "run_command_start",
        "client_request_id": "req-1",
        "tag": "cody-fixture",
        "script": "ls",
        "gesture": "modal",
    }))
    .unwrap();
    match &old {
        ClientMsg::RunCommandStart { source, .. } => assert_eq!(
            *source,
            RunStartSource::Typed {
                edited_from_offer: None
            }
        ),
        other => panic!("{other:?}"),
    }
    // And a plain typed run is sent without it.
    let value = serde_json::to_value(&old).unwrap();
    assert!(value.get("source").is_none(), "{value}");

    for (state, name) in [
        (OfferState::Live, "live"),
        (OfferState::ExpiredSession, "expired_session"),
        (OfferState::Expired, "expired"),
        (OfferState::Replaced, "replaced"),
        (OfferState::NotRunnableHere, "not_runnable_here"),
        (OfferState::Disabled, "disabled"),
    ] {
        assert_eq!(serde_json::to_value(state).unwrap(), name);
    }
}

#[test]
fn a_start_from_an_offer_parses_without_a_script_or_a_cwd() {
    // The daemon runs the stored text in the stored directory, so the app has
    // nothing to send for either: both keys are optional on the wire.
    let msg: ClientMsg = serde_json::from_value(serde_json::json!({
        "type": "run_command_start",
        "client_request_id": "req-offer-3",
        "tag": "cody-fixture",
        "gesture": "cmd_run",
        "source": { "kind": "offer", "offer_id": OFFER, "sha256": SHA },
    }))
    .expect("a start from an offer needs no script");
    match msg {
        ClientMsg::RunCommandStart {
            script,
            cwd,
            gesture,
            source,
            ..
        } => {
            assert_eq!(script, "", "an absent script is empty");
            assert_eq!(cwd, None);
            assert_eq!(gesture, RunGesture::CmdRun);
            assert_eq!(
                source,
                RunStartSource::Offer {
                    offer_id: OFFER.into(),
                    sha256: SHA.into(),
                }
            );
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_start_that_still_sends_a_script_with_its_offer_parses_and_the_script_is_only_carried() {
    // An app that still sends the displayed text parses as before; what runs
    // is decided by the daemon (tests/offer_command.rs).
    let msg: ClientMsg = serde_json::from_value(serde_json::json!({
        "type": "run_command_start",
        "client_request_id": "req-offer-4",
        "tag": "cody-fixture",
        "script": "echo something else",
        "cwd": "/tmp",
        "gesture": "shift_review",
        "source": { "kind": "offer", "offer_id": OFFER, "sha256": SHA },
    }))
    .expect("decode");
    match msg {
        ClientMsg::RunCommandStart { script, cwd, .. } => {
            assert_eq!(script, "echo something else");
            assert_eq!(cwd.as_deref(), Some("/tmp"));
        }
        other => panic!("{other:?}"),
    }
}

/// The refusals an offer run adds, as the app receives them in
/// `run_command_refused` (the codes are the contract; the detail is for people).
#[test]
fn the_offer_run_refusals_match_their_golden_files_and_keep_their_codes() {
    use nostromo::terminal::run::RunRefusal;
    let cases = [
        (
            "frame-run-command-refused-offer-needs-review.json",
            RunRefusal::OfferNeedsReview,
            "offer_needs_review",
        ),
        (
            "frame-run-command-refused-offer-wrong-gesture.json",
            RunRefusal::OfferWrongGesture,
            "offer_wrong_gesture",
        ),
        (
            "frame-run-command-refused-offer-not-live.json",
            RunRefusal::OfferNotLive("not_runnable_here"),
            "offer_not_live",
        ),
        (
            "frame-run-command-refused-offer-changed.json",
            RunRefusal::OfferChanged,
            "offer_changed",
        ),
        (
            "frame-run-command-refused-offer-too-new.json",
            RunRefusal::OfferTooNew,
            "offer_too_new",
        ),
    ];
    for (name, refusal, code) in cases {
        let frame = ServerMsg::RunCommandRefused {
            client_request_id: "req-offer-1".into(),
            code: refusal.code().into(),
            detail: refusal.detail(),
        };
        let text = check_golden(name, &frame);
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["type"], "run_command_refused", "{name}");
        assert_eq!(value["code"], code, "{name}");
    }
}
