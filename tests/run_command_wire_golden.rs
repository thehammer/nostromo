//! Golden wire frames for Run Command (slice 1a).
//!
//! `tests/fixtures/run_command/{client,frame}-run-command-*.json` are the exact
//! bytes serde produces for the `run_command_*` frames. The Mac's contract
//! tests (slice 1b) decode the same files, so they are never edited by hand:
//! after an intended change to the wire shape regenerate them by running this
//! test file in the RWX sandbox with `UPDATE_GOLDEN=1` and review the diff (the
//! Swift side must still decode them).
//!
//! Everything is fixed (timestamps included), so the output is reproducible.

use std::path::PathBuf;

use chrono::{TimeZone, Utc};
use nostromo::ipc::protocol::{
    ClientMsg, RunGesture, RunInfoWire, RunOutcome, RunOutputWire, RunSource, ServerMsg,
};
use serde::Serialize;

const RUN: &str = "6c1f2c0e-8a53-4a61-9f0e-3f3c5f1d2a10";
const OTHER_RUN: &str = "0b7d9a52-41c8-4d0b-b0a1-7a2e9c5e8d33";

fn fixture_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/run_command")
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

fn started_at() -> chrono::DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 2, 15, 4, 5).unwrap()
}

fn output() -> RunOutputWire {
    RunOutputWire {
        head: "first line\nsecond line\n".into(),
        tail: "last line\n".into(),
        omitted_lines: 98_000,
    }
}

fn client_frames() -> Vec<(&'static str, ClientMsg)> {
    vec![
        (
            "client-run-command-start.json",
            ClientMsg::RunCommandStart {
                client_request_id: "req-1".into(),
                tag: "cody-fixture".into(),
                script: "git log -3\nswift test --filter X".into(),
                cwd: Some("/Users/example/Code/project".into()),
                gesture: RunGesture::Modal,
                source: Default::default(),
            },
        ),
        (
            "client-run-command-start-home.json",
            ClientMsg::RunCommandStart {
                client_request_id: "req-2".into(),
                tag: "cody-fixture".into(),
                script: "pwd".into(),
                cwd: None,
                gesture: RunGesture::CmdRun,
                source: Default::default(),
            },
        ),
        (
            "client-run-command-stop.json",
            ClientMsg::RunCommandStop { run_id: RUN.into() },
        ),
        (
            "client-run-command-refusal-report.json",
            ClientMsg::RunCommandRefusalReport {
                op: "run".into(),
                channel: "app_control".into(),
            },
        ),
    ]
}

fn server_frames() -> Vec<(&'static str, ServerMsg)> {
    vec![
        (
            "frame-run-command-started.json",
            ServerMsg::RunCommandStarted {
                run_id: RUN.into(),
                client_request_id: Some("req-1".into()),
                tag: "cody-fixture".into(),
                script: "git log -3\nswift test --filter X".into(),
                cwd: "/Users/example/Code/project".into(),
                started_at: started_at(),
                source: RunSource::Typed,
                gesture: RunGesture::Modal,
            },
        ),
        (
            "frame-run-command-output.json",
            ServerMsg::RunCommandOutput {
                run_id: RUN.into(),
                text: "building…\n".into(),
                omitted_lines: 0,
            },
        ),
        (
            "frame-run-command-output-omitting.json",
            ServerMsg::RunCommandOutput {
                run_id: RUN.into(),
                text: String::new(),
                omitted_lines: 4_200,
            },
        ),
        (
            "frame-run-command-finished-exit.json",
            ServerMsg::RunCommandFinished {
                run_id: RUN.into(),
                outcome: RunOutcome::Exit,
                exit_code: Some(1),
                duration_ms: 1_234,
                output: output(),
            },
        ),
        (
            "frame-run-command-finished-stopped.json",
            ServerMsg::RunCommandFinished {
                run_id: RUN.into(),
                outcome: RunOutcome::Stopped,
                exit_code: None,
                duration_ms: 5_000,
                output: RunOutputWire::default(),
            },
        ),
        (
            "frame-run-command-finished-timed-out.json",
            ServerMsg::RunCommandFinished {
                run_id: RUN.into(),
                outcome: RunOutcome::TimedOut,
                exit_code: None,
                duration_ms: 1_800_000,
                output: RunOutputWire::default(),
            },
        ),
        (
            "frame-run-command-finished-could-not-start.json",
            ServerMsg::RunCommandFinished {
                run_id: RUN.into(),
                outcome: RunOutcome::CouldNotStart,
                exit_code: None,
                duration_ms: 0,
                output: RunOutputWire::default(),
            },
        ),
        (
            "frame-run-command-refused.json",
            ServerMsg::RunCommandRefused {
                client_request_id: "req-3".into(),
                code: "run_limit_reached".into(),
                detail: "3 commands are already running in this focus".into(),
            },
        ),
        (
            "frame-run-command-snapshot-begin.json",
            ServerMsg::RunCommandSnapshotBegin { runs: 2 },
        ),
        (
            "frame-run-command-snapshot-run-running.json",
            ServerMsg::RunCommandSnapshotRun {
                run: RunInfoWire {
                    run_id: OTHER_RUN.into(),
                    tag: "cody-fixture".into(),
                    script: "sleep 600".into(),
                    cwd: "/Users/example".into(),
                    started_at: started_at(),
                    source: RunSource::Typed,
                    gesture: RunGesture::Modal,
                    outcome: None,
                    exit_code: None,
                    duration_ms: None,
                    output: RunOutputWire::default(),
                },
            },
        ),
        (
            "frame-run-command-snapshot-run-finished.json",
            ServerMsg::RunCommandSnapshotRun {
                run: RunInfoWire {
                    run_id: RUN.into(),
                    tag: "cody-fixture".into(),
                    script: "false".into(),
                    cwd: "/Users/example".into(),
                    started_at: started_at(),
                    source: RunSource::Typed,
                    gesture: RunGesture::Modal,
                    outcome: Some(RunOutcome::Exit),
                    exit_code: Some(1),
                    duration_ms: Some(12),
                    output: output(),
                },
            },
        ),
        (
            "frame-run-command-snapshot-end.json",
            ServerMsg::RunCommandSnapshotEnd {
                delivered: 1,
                failed: 1,
            },
        ),
        (
            "frame-run-command-run-error.json",
            ServerMsg::RunCommandRunError {
                run_id: OTHER_RUN.into(),
                code: "frame_too_large".into(),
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
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert!(
            value["type"].as_str().unwrap().starts_with("run_command_"),
            "{name}"
        );
    }
}

#[test]
fn the_server_frames_match_their_golden_files_and_decode() {
    for (name, msg) in server_frames() {
        let text = check_golden(name, &msg);
        let back: ServerMsg = serde_json::from_str(&text).expect("decode");
        assert_eq!(rendered(&back), text, "{name} round-trips exactly");
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert!(
            value["type"].as_str().unwrap().starts_with("run_command_"),
            "{name}"
        );
    }
}

#[test]
fn optional_fields_are_omitted_when_absent_and_enums_are_snake_case() {
    let text = rendered(&client_frames()[1].1);
    let value: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert!(value.get("cwd").is_none());
    assert_eq!(value["gesture"], "cmd_run");

    let finished = rendered(&server_frames()[5].1);
    let value: serde_json::Value = serde_json::from_str(&finished).unwrap();
    assert_eq!(value["outcome"], "timed_out");
    assert!(value.get("exit_code").is_none());
}
