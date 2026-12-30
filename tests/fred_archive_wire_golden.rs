//! The golden frames of mail archiving on the local wire: what the Mac app sends
//! (`fred_archive`, `fred_undo_archive`), what the daemon answers
//! (`fred_archive_result`), and the archive list of `fred_state`.
//!
//! `tests/fixtures/fred/fred-archive-frames.json` is the exact bytes serde
//! produces for the values built below (pretty JSON, a trailing newline, fixed
//! times, nothing that varies run to run): one object with the arrays `client`,
//! `server` and `state`. The Swift Kit tests read the same file, so it is never
//! edited by hand: after an intended change to the wire shape, regenerate it
//! with
//!
//!   UPDATE_FIXTURES=1 cargo test --test fred_archive_wire_golden
//!
//! (in the RWX sandbox the variable must travel inside the command:
//! `rwx sandbox exec -- env UPDATE_FIXTURES=1 cargo test --test fred_archive_wire_golden`;
//! the written file is pulled back) and review the diff (the Swift side must
//! still decode it). Every value here is synthetic: no real message id, account
//! or token.

use std::collections::BTreeSet;
use std::path::PathBuf;

use chrono::{TimeZone, Utc};
use nostromo::ipc::fred_archive_verbs::{
    FredArchiveMessageId, FredArchiveOp, FredArchiveReason, FredArchiveRow, FredArchiveState,
};
use nostromo::ipc::protocol::{ClientMsg, ServerMsg};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::Value;

const FIXTURE: &str = "fred-archive-frames.json";

fn dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fred")
}

/// "Now" for every frame below, in ms.
fn now_ms() -> i64 {
    Utc.with_ymd_and_hms(2026, 12, 10, 15, 0, 0)
        .unwrap()
        .timestamp_millis()
}

fn rendered<T: Serialize>(value: &T) -> String {
    let mut text = serde_json::to_string_pretty(value).expect("serialise");
    text.push('\n');
    text
}

/// Compare `value`'s rendering with the committed file, or write the file when
/// `UPDATE_FIXTURES=1`. The file must also decode back into a `T` that renders
/// the same: a shape the daemon can write is a shape it can read.
fn check_golden<T: Serialize + DeserializeOwned>(name: &str, value: &T) {
    let want = rendered(value);
    let path = dir().join(name);
    if std::env::var("UPDATE_FIXTURES").as_deref() == Ok("1") {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, &want).unwrap_or_else(|e| panic!("write {path:?}: {e}"));
        return;
    }
    let have = std::fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!("{path:?} is missing ({e}); generate it with UPDATE_FIXTURES=1 on this test file")
    });
    assert!(
        have == want,
        "{name} drifted from what serde produces; if the change is intended, regenerate it \
         with UPDATE_FIXTURES=1 and review the diff\n--- file\n{have}\n--- serde\n{want}"
    );
    assert!(
        have.ends_with('\n') && !have.ends_with("\n\n"),
        "{name}: one trailing newline"
    );
    let decoded: T = serde_json::from_str(&have).unwrap_or_else(|e| panic!("{name}: {e}"));
    assert_eq!(
        serde_json::to_value(&decoded).unwrap(),
        serde_json::from_str::<Value>(&have).unwrap(),
        "{name}: does not round-trip"
    );
}

// ── The values ────────────────────────────────────────────────────────────────

#[derive(Serialize, Deserialize)]
struct Fixture {
    client: Vec<ClientMsg>,
    server: Vec<ServerMsg>,
    state: Vec<ServerMsg>,
}

fn fixture() -> Fixture {
    Fixture {
        client: client_frames(),
        server: result_frames(),
        state: vec![state_with_archive_rows(), state_without_archive_rows()],
    }
}

/// An archive of a plain id, and an undo of a merged-mode `<label>:<id>` one.
fn client_frames() -> Vec<ClientMsg> {
    vec![
        ClientMsg::FredArchive {
            request_id: "req-archive-1".into(),
            message_id: FredArchiveMessageId::Valid("AAMk-FAKE-0001".into()),
            committed_at_ms: now_ms(),
            operator_nonce: Some("nonce-FAKE-0000".into()),
        },
        ClientMsg::FredUndoArchive {
            request_id: "req-undo-1".into(),
            message_id: FredArchiveMessageId::Valid("work:AAMk-FAKE-0002".into()),
            requested_at_ms: now_ms() + 3_000,
            operator_nonce: None,
        },
    ]
}

/// Every reason the daemon can give, with the operation it answers.
fn every_refusal() -> Vec<(FredArchiveReason, FredArchiveOp)> {
    use FredArchiveOp as O;
    use FredArchiveReason as R;
    // Wildcard-free: a new reason does not compile until it is listed here
    // (and so reaches the golden file).
    fn listed(r: FredArchiveReason) {
        match r {
            R::NotOperatorApp
            | R::InvalidRequest
            | R::NotInInbox
            | R::NotMicrosoft
            | R::UndoNotAllowed
            | R::NeedsPermission
            | R::AlreadyGone
            | R::Throttled
            | R::ServerError
            | R::Network
            | R::SignInExpired
            | R::InArchiveFolder
            | R::Unconfirmed
            | R::Unknown => {}
        }
    }
    let all = vec![
        (R::NotOperatorApp, O::Archive),
        (R::InvalidRequest, O::Archive),
        (R::NotInInbox, O::Archive),
        (R::NotMicrosoft, O::Archive),
        (R::UndoNotAllowed, O::Undo),
        (R::NeedsPermission, O::Archive),
        (R::AlreadyGone, O::Archive),
        (R::Throttled, O::Archive),
        (R::ServerError, O::Archive),
        (R::Network, O::Archive),
        (R::SignInExpired, O::Archive),
        (R::InArchiveFolder, O::Undo),
        (R::Unconfirmed, O::Archive),
    ];
    all.iter().for_each(|(r, _)| listed(*r));
    all
}

fn result(
    request_id: String,
    op: FredArchiveOp,
    reason: Option<FredArchiveReason>,
    message_id: Option<&str>,
) -> ServerMsg {
    ServerMsg::FredArchiveResult {
        request_id,
        op,
        ok: reason.is_none(),
        reason,
        message_id: message_id.map(str::to_owned),
    }
}

/// An ok archive, an ok undo, one refusal per reason, and the refusal of a
/// request that named no valid message.
fn result_frames() -> Vec<ServerMsg> {
    let mut frames = vec![
        result(
            "req-archive-1".into(),
            FredArchiveOp::Archive,
            None,
            Some("AAMk-FAKE-0001"),
        ),
        result(
            "req-undo-1".into(),
            FredArchiveOp::Undo,
            None,
            Some("work:AAMk-FAKE-0002"),
        ),
    ];
    frames.extend(
        every_refusal()
            .into_iter()
            .enumerate()
            .map(|(i, (reason, op))| {
                result(
                    format!("req-refused-{}", i + 1),
                    op,
                    Some(reason),
                    Some("AAMk-FAKE-0003"),
                )
            }),
    );
    frames.push(result(
        "req-invalid-1".into(),
        FredArchiveOp::Archive,
        Some(FredArchiveReason::InvalidRequest),
        None,
    ));
    frames
}

fn state_without_archive_rows() -> ServerMsg {
    ServerMsg::fred_state(Default::default(), Default::default(), None, Vec::new())
}

fn state_with_archive_rows() -> ServerMsg {
    let row = |id: &str, state: FredArchiveState| FredArchiveRow {
        message_id: id.into(),
        state,
    };
    let mut frame = state_without_archive_rows();
    let ServerMsg::FredState { archive, .. } = &mut frame else {
        panic!("a FredState")
    };
    *archive = vec![
        row("AAMk-FAKE-0001", FredArchiveState::Pending),
        row("work:AAMk-FAKE-0002", FredArchiveState::Archived),
        row("AAMk-FAKE-0004", FredArchiveState::MovingBack),
    ];
    frame
}

// ── The golden file ───────────────────────────────────────────────────────────

/// Each frame of `section`, on its own, decodes and encodes back to itself.
fn assert_each_frame_round_trips<T: Serialize + DeserializeOwned>(file: &Value, section: &str) {
    let frames = file[section]
        .as_array()
        .unwrap_or_else(|| panic!("`{section}` is an array"));
    assert!(!frames.is_empty(), "`{section}` has frames");
    for frame in frames {
        let decoded: T = serde_json::from_value(frame.clone())
            .unwrap_or_else(|e| panic!("{section}: {e}: {frame}"));
        assert_eq!(&serde_json::to_value(&decoded).unwrap(), frame, "{section}");
    }
}

// One test on purpose: under UPDATE_FIXTURES=1 the file is read only after it
// has been written.
#[test]
fn the_fred_archive_frames_are_the_golden_file_and_each_one_round_trips() {
    check_golden(FIXTURE, &fixture());

    let text = std::fs::read_to_string(dir().join(FIXTURE)).unwrap();
    let file: Value = serde_json::from_str(&text).unwrap();
    assert_each_frame_round_trips::<ClientMsg>(&file, "client");
    assert_each_frame_round_trips::<ServerMsg>(&file, "server");
    assert_each_frame_round_trips::<ServerMsg>(&file, "state");
}

// ── What the golden frames say ────────────────────────────────────────────────

#[test]
fn the_golden_results_name_every_reason_once_plus_an_invalid_request_with_no_message_id() {
    let frames = serde_json::to_value(result_frames()).unwrap();
    let frames = frames.as_array().unwrap();

    let reasons: BTreeSet<&str> = frames.iter().filter_map(|f| f["reason"].as_str()).collect();
    assert_eq!(
        reasons,
        [
            "not_operator_app",
            "invalid_request",
            "not_in_inbox",
            "not_microsoft",
            "undo_not_allowed",
            "needs_permission",
            "already_gone",
            "throttled",
            "server_error",
            "network",
            "sign_in_expired",
            "in_archive_folder",
            "unconfirmed",
        ]
        .into_iter()
        .collect()
    );

    let ok_ops: Vec<&str> = frames
        .iter()
        .filter(|f| f["ok"] == true)
        .map(|f| f["op"].as_str().unwrap())
        .collect();
    assert_eq!(ok_ops, ["archive", "undo"]);

    let unnamed: Vec<&Value> = frames
        .iter()
        .filter(|f| f.get("message_id").is_none())
        .collect();
    assert_eq!(unnamed.len(), 1);
    assert_eq!(unnamed[0]["reason"], "invalid_request");

    for f in frames {
        assert_eq!(f["type"], "fred_archive_result", "{f}");
        assert_eq!(f["ok"], f.get("reason").is_none(), "{f}");
    }
}

#[test]
fn the_golden_state_frames_list_every_archive_state_and_omit_an_empty_list() {
    let listed = serde_json::to_value(state_with_archive_rows()).unwrap();
    assert_eq!(listed["type"], "fred_state");
    let states: Vec<&str> = listed["archive"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["state"].as_str().unwrap())
        .collect();
    assert_eq!(states, ["pending", "archived", "moving_back"]);

    let empty = serde_json::to_value(state_without_archive_rows()).unwrap();
    assert_eq!(empty["type"], "fred_state");
    assert!(empty.get("archive").is_none(), "{empty}");
}
