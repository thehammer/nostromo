//! The golden frames of device sharing, daemon to the Mac app and to a paired phone.
//!
//! `tests/fixtures/device_sharing/*.json` is the exact bytes serde produces for the
//! frames built below (pretty JSON, a trailing newline, fixed times, nothing that
//! varies run to run). The Swift tests read the same files, so they are never edited
//! by hand: after an intended change to the wire shape, regenerate them with
//!
//!   UPDATE_FIXTURES=1 cargo test --test device_sharing_wire_golden
//!
//! and review the diff (the Swift side must still decode them).
//!
//! Each frame is also decoded back from its file and must serialise to the same JSON,
//! so a shape the daemon can write is a shape it (and an older reader's `ignore the
//! rest` rule) can read.

use std::path::PathBuf;

use chrono::{DateTime, TimeZone, Utc};
use nostromo::ipc::device_sharing::{
    AccessWire, ActionWire, AvailableWire, Blocker, BlockerCode, DeviceSharingStateWire,
    HealthWire, KeptWire, MarkWire, SessionSharingWire, SharedKind, SharingSetting,
};
use nostromo::ipc::protocol::{AttachRefusal, ServerMsg};
use serde_json::Value;

fn dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/device_sharing")
}

fn at(day: u32, h: u32, m: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, day, h, m, 0).unwrap()
}

/// serde's rendering of `msg`, as a fixture file holds it.
fn rendered(msg: &ServerMsg) -> String {
    let mut text = serde_json::to_string_pretty(msg).expect("serialise");
    text.push('\n');
    text
}

/// Compare `msg`'s rendering with the committed file, or write the file when
/// `UPDATE_FIXTURES=1`.
fn check_golden(name: &str, msg: &ServerMsg) {
    let want = rendered(msg);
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
    // What the Mac decodes is what the daemon would send back out.
    let decoded: ServerMsg = serde_json::from_str(&have).unwrap_or_else(|e| panic!("{name}: {e}"));
    assert_eq!(
        serde_json::to_value(&decoded).unwrap(),
        serde_json::from_str::<Value>(&have).unwrap(),
        "{name}: does not round-trip"
    );
}

fn blocker(code: BlockerCode) -> Blocker {
    Blocker::bare(code)
}

fn mark(code: &str, when: DateTime<Utc>) -> MarkWire {
    MarkWire {
        code: code.into(),
        at: when,
        env: None,
        from_remote_shell: None,
    }
}

fn row(tag: &str, access: AccessWire, action: ActionWire) -> SessionSharingWire {
    SessionSharingWire {
        tag: tag.into(),
        access,
        shared: SharedKind::None,
        shared_at: None,
        kept_at: None,
        action,
        blockers: vec![],
        marks: vec![],
        send_blockers: vec![],
    }
}

/// One of every shape a session's row takes.
fn state_mixed() -> ServerMsg {
    let open = row("cody-1", AccessWire::Send, ActionWire::Keep);

    let shared = SessionSharingWire {
        shared: SharedKind::ByYou,
        shared_at: Some(at(4, 9, 30)),
        marks: vec![mark("work_item", at(3, 15, 0))],
        send_blockers: vec!["no_device_accepted".into()],
        ..row("cody-2", AccessWire::Read, ActionWire::Keep)
    };

    let remote_env = Some("production".to_string());
    let held = SessionSharingWire {
        blockers: vec![Blocker {
            at: Some(at(4, 8, 5)),
            env: remote_env.clone(),
            ..blocker(BlockerCode::RemoteShell)
        }],
        marks: vec![MarkWire {
            env: remote_env,
            ..mark("remote_shell", at(4, 8, 5))
        }],
        ..row("cody-3", AccessWire::MacOnly, ActionWire::Share)
    };

    let kept = SessionSharingWire {
        kept_at: Some(at(4, 10, 0)),
        blockers: vec![Blocker {
            at: Some(at(4, 10, 0)),
            ..blocker(BlockerCode::KeptByYou)
        }],
        ..row("cody-4", AccessWire::MacOnly, ActionWire::Share)
    };

    let protected = SessionSharingWire {
        blockers: vec![Blocker::protected_repo("admin-portal".into())],
        ..row("cody-5", AccessWire::MacOnly, ActionWire::None)
    };

    let carried = SessionSharingWire {
        blockers: vec![Blocker {
            at: Some(at(2, 12, 0)),
            from_remote_shell: Some(true),
            ..blocker(BlockerCode::Propagated)
        }],
        marks: vec![MarkWire {
            from_remote_shell: Some(true),
            ..mark("propagated", at(2, 12, 0))
        }],
        ..row("cody-6", AccessWire::MacOnly, ActionWire::Share)
    };

    let by_default = SessionSharingWire {
        shared: SharedKind::ByDefault,
        marks: vec![mark("seeded", at(1, 7, 45))],
        send_blockers: vec!["focus_switch_off".into()],
        ..row("cody-7", AccessWire::Read, ActionWire::Keep)
    };

    let unexplained = SessionSharingWire {
        blockers: vec![Blocker {
            at: Some(at(1, 0, 0)),
            ..blocker(BlockerCode::NoReasonRecorded)
        }],
        marks: vec![mark("no_reason_recorded", at(1, 0, 0))],
        ..row("cody-8", AccessWire::MacOnly, ActionWire::Share)
    };

    ServerMsg::DeviceSharingState {
        state: DeviceSharingStateWire {
            setting: SharingSetting {
                share_sessions_with_devices: true,
                also_share_remote_shell_sessions: false,
                also_share_unreasoned_marks: false,
            },
            available: AvailableWire::Yes,
            health: HealthWire::Ok,
            uplink_connected: true,
            sessions: vec![
                open,
                shared,
                held,
                kept,
                protected,
                carried,
                by_default,
                unexplained,
            ],
        },
    }
}

fn result_not_overridable() -> ServerMsg {
    ServerMsg::DeviceSharingResult {
        request_id: "r-session".into(),
        ok: false,
        code: Some("not_overridable".into()),
    }
}

fn refused(tag: &str, reason: &str, shareable: bool) -> ServerMsg {
    ServerMsg::SessionAttachRefused {
        tag: tag.into(),
        host: Some("sendai".into()),
        reason: AttachRefusal::StaysOnHost,
        kept: Some(KeptWire {
            reason: reason.into(),
            shareable,
        }),
    }
}

#[test]
fn state_mixed_is_what_serde_produces() {
    check_golden("state-mixed.json", &state_mixed());
}

#[test]
fn result_not_overridable_is_what_serde_produces() {
    check_golden("result-not-overridable.json", &result_not_overridable());
}

#[test]
fn attach_refused_kept_remote_shell_is_what_serde_produces() {
    check_golden(
        "attach-refused-kept-remote-shell.json",
        &refused("cody-3", "remote_shell", true),
    );
}

#[test]
fn attach_refused_kept_kept_by_you_is_what_serde_produces() {
    check_golden(
        "attach-refused-kept-kept-by-you.json",
        &refused("cody-4", "kept_by_you", true),
    );
}

#[test]
fn a_refusal_without_a_reason_to_tell_carries_no_kept_key() {
    // The older shape: a protected repo, a built-in, an unknown tag. An older phone
    // and a newer one read the same frame.
    let msg = ServerMsg::SessionAttachRefused {
        tag: "cody-5".into(),
        host: Some("sendai".into()),
        reason: AttachRefusal::StaysOnHost,
        kept: None,
    };
    let v = serde_json::to_value(&msg).unwrap();
    assert!(v.get("kept").is_none(), "{v}");
    let older: ServerMsg = serde_json::from_value(serde_json::json!({
        "type": "session_attach_refused", "tag": "cody-5", "host": "sendai",
        "reason": "stays_on_host",
    }))
    .unwrap();
    assert_eq!(serde_json::to_value(&older).unwrap(), v);
}

#[test]
fn a_reader_that_does_not_know_a_newer_blocker_or_field_still_reads_the_state() {
    // The Mac app must not lose the whole frame to one field a newer daemon adds.
    // (The daemon's own types are strict about codes; the Swift side is told so by
    // the fixture. Here: an extra key on a row and on the frame is ignored.)
    let mut v = serde_json::to_value(state_mixed()).unwrap();
    v["state"]["a_field_from_the_future"] = Value::Bool(true);
    v["state"]["sessions"][0]["another"] = Value::from(3);
    let decoded: ServerMsg = serde_json::from_value(v).expect("unknown keys are ignored");
    assert!(matches!(decoded, ServerMsg::DeviceSharingState { .. }));
}

#[test]
fn the_fixture_directory_holds_exactly_the_four_frames() {
    if std::env::var("UPDATE_FIXTURES").as_deref() == Ok("1") {
        return;
    }
    let mut names: Vec<String> = std::fs::read_dir(dir())
        .expect("tests/fixtures/device_sharing exists; generate it with UPDATE_FIXTURES=1")
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(
        names,
        [
            "attach-refused-kept-kept-by-you.json",
            "attach-refused-kept-remote-shell.json",
            "result-not-overridable.json",
            "state-mixed.json",
        ]
    );
}
