//! Run Command, slice 1a, over real sockets: the operator app runs one command
//! with no terminal.
//!
//! These pin the contract of `run_command_start`, `run_command_stop` and
//! `run_command_refusal_report` on the IPC server and of the run frames the
//! daemon answers with:
//!
//! * only the verified Mac app, on a connection that declared `run_command_ui`,
//!   may start a run. Every other local peer is refused `run_command_forbidden`
//!   and audited with its pid and exe; every frame from a TCP peer is refused
//!   `requires_secure_connection` before dispatch and audited `channel: "tcp"`;
//! * a run is one `<shell> -l -c <script>` invocation in the requested
//!   directory (`$HOME` when none) with the terminals' scrubbed environment,
//!   no terminal, no pane, stdin from `/dev/null`, stdout and stderr in order;
//! * output reaches the starting connection live, then `run_command_finished`
//!   says how it ended; floods keep a head and a tail and an exact count;
//! * the limits, refusal codes and their audit lines;
//! * what is kept for the next connection, and what shutdown leaves behind;
//! * the session in the focus is never told.
//!
//! The login shell is a fake (see `tests/support/run_rig.rs`). Where a run's
//! output may and may not go is `tests/run_command_privacy.rs`.

use std::time::{Duration, Instant};

use nostromo::ipc::protocol::{
    ClientMsg, RunGesture, RunInfoWire, RunOutcome, RunOutputWire, RunSource, ServerMsg,
};
use nostromo::terminal::run::RunLimits;
use nostromo::terminal::MAX_REFUSALS_PER_WINDOW;
use serde_json::{json, Value};

#[path = "support/run_rig.rs"]
mod rig;
use rig::*;

fn refusal_lines(daemon: &Daemon) -> Vec<Value> {
    daemon
        .audit()
        .into_iter()
        .filter(|l| l["event"] == "run_refused")
        .collect()
}

fn secure_refusals(frames: &[ServerMsg]) -> usize {
    frames
        .iter()
        .filter(|m| {
            matches!(m, ServerMsg::Error { message } if message.starts_with("requires_secure_connection"))
        })
        .count()
}

// ── the wire ─────────────────────────────────────────────────────────────────

#[test]
fn the_run_frames_are_tagged_snake_case_like_the_terminal_frames() {
    let types = |v: Value| v["type"].as_str().unwrap().to_string();
    let start = ClientMsg::RunCommandStart {
        client_request_id: "r".into(),
        tag: "t".into(),
        script: "echo".into(),
        cwd: None,
        gesture: RunGesture::Modal,
        source: Default::default(),
    };
    assert_eq!(
        types(serde_json::to_value(&start).unwrap()),
        "run_command_start"
    );
    assert_eq!(
        types(serde_json::to_value(ClientMsg::RunCommandStop { run_id: "x".into() }).unwrap()),
        "run_command_stop"
    );
    assert_eq!(
        types(
            serde_json::to_value(ClientMsg::RunCommandRefusalReport {
                op: "run".into(),
                channel: "app_control".into()
            })
            .unwrap()
        ),
        "run_command_refusal_report"
    );
    let now = chrono::Utc::now();
    let info = RunInfoWire {
        run_id: "r".into(),
        tag: "t".into(),
        script: "s".into(),
        cwd: "/".into(),
        started_at: now,
        source: RunSource::Typed,
        gesture: RunGesture::CmdRun,
        outcome: Some(RunOutcome::TimedOut),
        exit_code: None,
        duration_ms: Some(5),
        output: RunOutputWire::default(),
    };
    let frames = [
        (
            ServerMsg::RunCommandStarted {
                run_id: "r".into(),
                client_request_id: None,
                tag: "t".into(),
                script: "s".into(),
                cwd: "/".into(),
                started_at: now,
                source: RunSource::Typed,
                gesture: RunGesture::ShiftReview,
            },
            "run_command_started",
        ),
        (
            ServerMsg::RunCommandOutput {
                run_id: "r".into(),
                text: "x".into(),
                omitted_lines: 0,
            },
            "run_command_output",
        ),
        (
            ServerMsg::RunCommandFinished {
                run_id: "r".into(),
                outcome: RunOutcome::CouldNotStart,
                exit_code: None,
                duration_ms: 1,
                output: RunOutputWire::default(),
            },
            "run_command_finished",
        ),
        (
            ServerMsg::RunCommandRefused {
                client_request_id: "r".into(),
                code: "c".into(),
                detail: "d".into(),
            },
            "run_command_refused",
        ),
        (
            ServerMsg::RunCommandSnapshotBegin { runs: 1 },
            "run_command_snapshot_begin",
        ),
        (
            ServerMsg::RunCommandSnapshotRun { run: info },
            "run_command_snapshot_run",
        ),
        (
            ServerMsg::RunCommandSnapshotEnd {
                delivered: 1,
                failed: 0,
            },
            "run_command_snapshot_end",
        ),
        (
            ServerMsg::RunCommandRunError {
                run_id: "r".into(),
                code: "frame_too_large".into(),
            },
            "run_command_run_error",
        ),
    ];
    for (frame, want) in frames {
        let v = serde_json::to_value(&frame).unwrap();
        assert_eq!(v["type"], want);
        // And the decoder reads what the encoder wrote.
        let back: ServerMsg = serde_json::from_value(v).unwrap();
        assert_eq!(serde_json::to_value(&back).unwrap()["type"], want);
    }
    // The closed vocabularies the audit and the app rely on.
    for (gesture, name) in [
        (RunGesture::Modal, "modal"),
        (RunGesture::ShiftReview, "shift_review"),
        (RunGesture::CmdRun, "cmd_run"),
    ] {
        assert_eq!(serde_json::to_value(gesture).unwrap(), name);
    }
    for (outcome, name) in [
        (RunOutcome::Exit, "exit"),
        (RunOutcome::Stopped, "stopped"),
        (RunOutcome::TimedOut, "timed_out"),
        (RunOutcome::CouldNotStart, "could_not_start"),
    ] {
        assert_eq!(serde_json::to_value(outcome).unwrap(), name);
    }
    assert_eq!(serde_json::to_value(RunSource::Typed).unwrap(), "typed");
}

#[test]
fn the_client_run_frames_decode_from_their_documented_json() {
    let start: ClientMsg = serde_json::from_value(json!({
        "type": "run_command_start",
        "client_request_id": "req-1",
        "tag": "cody-x",
        "script": "ls\npwd",
        "cwd": "/tmp",
        "gesture": "shift_review"
    }))
    .unwrap();
    assert!(matches!(
        start,
        ClientMsg::RunCommandStart { ref client_request_id, ref tag, ref script, cwd: Some(ref cwd), gesture: RunGesture::ShiftReview, .. }
            if client_request_id == "req-1" && tag == "cody-x" && script == "ls\npwd" && cwd == "/tmp"
    ));
    let no_cwd: ClientMsg = serde_json::from_value(json!({
        "type": "run_command_start",
        "client_request_id": "req-2",
        "tag": "cody-x",
        "script": "ls",
        "gesture": "modal"
    }))
    .unwrap();
    assert!(matches!(
        no_cwd,
        ClientMsg::RunCommandStart { cwd: None, .. }
    ));
    let stop: ClientMsg =
        serde_json::from_value(json!({"type": "run_command_stop", "run_id": "abc"})).unwrap();
    assert!(matches!(stop, ClientMsg::RunCommandStop { ref run_id } if run_id == "abc"));
    let report: ClientMsg = serde_json::from_value(json!({
        "type": "run_command_refusal_report", "op": "menu", "channel": "app_control"
    }))
    .unwrap();
    assert!(matches!(
        report,
        ClientMsg::RunCommandRefusalReport { ref op, ref channel } if op == "menu" && channel == "app_control"
    ));
}

#[tokio::test]
async fn the_welcome_advertises_run_command_v1_on_every_transport() {
    let d = Daemon::start(&[Peer::App, Peer::Script]).await;
    let app = d.app().await;
    let script = d.script().await;
    let tcp = d.tcp().await;
    for (who, c) in [
        ("app", &app.features),
        ("script", &script.features),
        ("tcp", &tcp.features),
    ] {
        assert!(
            c.iter().any(|f| f == "run_command_v1"),
            "{who}'s Welcome.features: {c:?}"
        );
    }
}

// ── R1-1 .. R1-5: a run ──────────────────────────────────────────────────────

#[tokio::test]
async fn the_operator_app_runs_a_script_and_is_told_started_output_finished() {
    let d = Daemon::start(&[Peer::App]).await;
    let mut app = d.app().await;
    let panes_before = d.pane_ids(TAG);
    let from = app.mark();

    let req = app
        .start(TAG, "echo hello\necho oops >&2\nexit 4", Some(&d.work))
        .await;
    let run_id = app.started(&req).await;
    let fin = app.finished(&run_id).await;
    assert_eq!(fin.outcome, RunOutcome::Exit);
    assert_eq!(fin.exit_code, Some(4));
    assert_eq!(
        fin.output.head, "hello\noops\n",
        "stdout and stderr in printed order"
    );
    assert_eq!(fin.output.tail, "");
    assert_eq!(fin.output.omitted_lines, 0);
    assert!(fin.duration_ms < 15_000);

    // The started frame carries the request.
    let started = app
        .log
        .iter()
        .find_map(|m| match m {
            ServerMsg::RunCommandStarted {
                run_id: id,
                client_request_id,
                tag,
                script,
                cwd,
                source,
                gesture,
                ..
            } if *id == run_id => Some((
                client_request_id.clone(),
                tag.clone(),
                script.clone(),
                cwd.clone(),
                *source,
                *gesture,
            )),
            _ => None,
        })
        .unwrap();
    assert_eq!(started.0.as_deref(), Some(req.as_str()));
    assert_eq!(started.1, TAG);
    assert_eq!(started.2, "echo hello\necho oops >&2\nexit 4");
    assert_eq!(started.3, d.work.display().to_string());
    assert_eq!(started.4, RunSource::Typed);
    assert_eq!(started.5, RunGesture::Modal);

    // Exactly one finished frame, after the started one.
    let kinds: Vec<String> = app.log[from..]
        .iter()
        .filter(|m| is_run_frame(m))
        .map(msg_type)
        .collect();
    assert_eq!(
        kinds.first().map(String::as_str),
        Some("run_command_started")
    );
    assert_eq!(
        kinds.last().map(String::as_str),
        Some("run_command_finished")
    );
    assert_eq!(
        kinds
            .iter()
            .filter(|k| *k == "run_command_finished")
            .count(),
        1
    );

    // One shell, no terminal, no pane, nothing about either on the wire.
    assert_eq!(d.invocation_count(), 1);
    assert_eq!(d.terminal_count(), 0, "a run creates no terminal record");
    assert_eq!(d.pane_ids(TAG), panes_before, "a run creates no pane");
    app.sync().await;
    let stray: Vec<String> = app.log[from..]
        .iter()
        .map(msg_type)
        .filter(|t| t.starts_with("terminal") || t == "focus_layout" || t == "pane_content")
        .collect();
    assert!(
        stray.is_empty(),
        "terminal or pane frames after a run: {stray:?}"
    );
}

#[tokio::test]
async fn a_script_runs_in_the_requested_directory_and_in_home_when_none_is_given() {
    let d = Daemon::start(&[Peer::App]).await;
    let mut app = d.app().await;
    let (_, here) = app.run("pwd", Some(&d.work)).await;
    assert_eq!(here.output.head, format!("{}\n", d.work.display()));
    let (_, home) = app.run("pwd", None).await;
    assert_eq!(home.output.head, format!("{}\n", d.home.display()));
}

#[tokio::test]
async fn a_run_gets_the_scrubbed_environment_a_login_profile_variable_and_the_terminal_identity() {
    let d = Daemon::start(&[Peer::App]).await;
    // The daemon's own environment really holds every scrubbed name.
    for var in LEAKY_VARS {
        assert!(
            std::env::var(var).is_ok_and(|v| !v.is_empty()),
            "{var} must be in the daemon's environment for this test to mean anything"
        );
    }
    assert!(std::env::var_os("PROFVAR").is_none());
    let mut app = d.app().await;
    let (_, fin) = app.run("echo \"[$NOSTROMO_PTY_ID]\"", Some(&d.work)).await;
    assert_eq!(fin.output.head, "[]\n");
    let names = LEAKY_VARS.join("|");
    let (_, fin) = app
        .run(
            &format!("env | grep -cE '^({names})=' || true\necho \"$PROFVAR|$TERM|$TERM_PROGRAM\""),
            Some(&d.work),
        )
        .await;
    assert_eq!(
        fin.output.head, "0\nfromprofile|dumb|Nostromo\n",
        "no scrubbed variable, the profile's variable present, TERM=dumb, TERM_PROGRAM=Nostromo"
    );
}

#[tokio::test]
async fn stdin_is_empty_so_a_read_finishes_at_once() {
    let d = Daemon::start(&[Peer::App]).await;
    let mut app = d.app().await;
    let begun = Instant::now();
    let (_, fin) = app.run("read x; echo \"got:$x\"", Some(&d.work)).await;
    assert_eq!(fin.output.head, "got:\n");
    assert_eq!(fin.outcome, RunOutcome::Exit);
    assert!(begun.elapsed() < Duration::from_secs(5));
}

#[tokio::test]
async fn live_output_reaches_the_starting_connection_within_a_second_at_the_default_flush() {
    let d = Daemon::start_with(
        &[Peer::App],
        Opts {
            limits: RunLimits {
                stop_grace: Duration::from_millis(500),
                ..RunLimits::default()
            },
            ..Opts::default()
        },
    )
    .await;
    let mut app = d.app().await;
    let req = app
        .start(TAG, "echo first-line; sleep 600", Some(&d.work))
        .await;
    let id = app.started(&req).await;
    let begun = Instant::now();
    app.wait_since_for(0, "live output", Duration::from_secs(1), |m| {
        matches!(m, ServerMsg::RunCommandOutput { run_id, text, .. } if *run_id == id && text.contains("first-line"))
    })
    .await;
    assert!(begun.elapsed() < Duration::from_secs(1));
    assert!(
        !app.log.iter().any(|m| fin_of(m, &id).is_some()),
        "still running"
    );
    app.stop(&id).await;
    assert_eq!(app.finished(&id).await.outcome, RunOutcome::Stopped);
}

// ── R1-6, R1-7: stop and timeout ─────────────────────────────────────────────

#[tokio::test]
async fn the_app_can_stop_a_sleeping_command_within_six_seconds() {
    let d = Daemon::start_with(
        &[Peer::App],
        Opts {
            limits: RunLimits::default(),
            ..Opts::default()
        },
    )
    .await;
    let mut app = d.app().await;
    let req = app.start(TAG, "sleep 600", Some(&d.work)).await;
    let id = app.started(&req).await;
    let asked = Instant::now();
    app.stop(&id).await;
    let fin = app.finished(&id).await;
    assert!(
        asked.elapsed() < Duration::from_secs(6),
        "took {:?}",
        asked.elapsed()
    );
    assert_eq!(fin.outcome, RunOutcome::Stopped);
}

#[tokio::test]
async fn a_command_that_ignores_interrupts_is_killed_by_a_stop_and_leaves_nothing_behind() {
    let d = Daemon::start(&[Peer::App]).await;
    let mut app = d.app().await;
    let pidfile = d.file("sleeper.pid");
    let req = app
        .start(
            TAG,
            &format!(
                "trap '' INT\nsleep 600 &\necho $! > '{}'\nwait",
                pidfile.display()
            ),
            Some(&d.work),
        )
        .await;
    let id = app.started(&req).await;
    eventually("the sleeper to exist", || pid_from(&pidfile).is_some()).await;
    let sleeper = pid_from(&pidfile).unwrap();
    let asked = Instant::now();
    app.stop(&id).await;
    let fin = app.finished(&id).await;
    assert_eq!(fin.outcome, RunOutcome::Stopped);
    assert!(asked.elapsed() < Duration::from_secs(6));
    eventually("the sleeper to be gone", || !alive(sleeper)).await;
}

#[tokio::test]
async fn a_command_still_running_at_the_timeout_ends_timed_out() {
    let d = Daemon::start_with(
        &[Peer::App],
        Opts {
            limits: RunLimits {
                timeout: Duration::from_millis(500),
                ..quick_limits()
            },
            ..Opts::default()
        },
    )
    .await;
    let mut app = d.app().await;
    let (_, fin) = app.run("sleep 600", Some(&d.work)).await;
    assert_eq!(fin.outcome, RunOutcome::TimedOut);
}

// ── R1-8: a flood, over the wire at the real limits ──────────────────────────

#[tokio::test]
async fn a_hundred_thousand_lines_over_the_wire_keep_a_bounded_head_and_tail_and_count_the_rest() {
    let d = Daemon::start_with(
        &[Peer::App],
        Opts {
            limits: RunLimits {
                stop_grace: Duration::from_millis(300),
                ..RunLimits::default()
            },
            ..Opts::default()
        },
    )
    .await;
    let mut app = d.app().await;
    let (id, fin) = app
        .run(
            "awk 'BEGIN { for (i = 1; i <= 100000; i++) print \"line \" i }'",
            Some(&d.work),
        )
        .await;
    let lines = |s: &str| s.lines().count() as u64;
    assert!(lines(&fin.output.head) + lines(&fin.output.tail) <= 2_000);
    assert!(fin.output.head.len() + fin.output.tail.len() <= 256 * 1024);
    assert_eq!(
        lines(&fin.output.head) + lines(&fin.output.tail) + fin.output.omitted_lines,
        100_000
    );
    assert!(fin.output.head.starts_with("line 1\n"));
    assert!(fin.output.tail.ends_with("line 100000\n"));
    // No single frame is large, and the live text stays within half the budget.
    app.settle_ms(300).await;
    for raw in &app.raw {
        assert!(raw.len() < 400 * 1024, "a {}-byte frame", raw.len());
    }
    assert!(app.live_text(&id).len() <= 128 * 1024 + 8 * 1024);
    // The audit holds the true counts.
    let finished = d
        .wait_audit("run_finished", 1, |l| l["event"] == "run_finished")
        .await;
    assert_eq!(finished[0]["output_lines"], 100_000);
}

// ── R1-9, R1-10 and the refusal codes ────────────────────────────────────────

#[tokio::test]
async fn a_fourth_running_command_in_one_focus_is_refused_with_its_detail_and_starts_nothing() {
    let d = Daemon::start(&[Peer::App]).await;
    let mut app = d.app().await;
    for _ in 0..3 {
        let req = app.start(TAG, "sleep 600", Some(&d.work)).await;
        app.started(&req).await;
    }
    eventually("three shells", || d.invocation_count() == 3).await;
    let req = app.start(TAG, "echo fourth", Some(&d.work)).await;
    let (code, detail) = app.refusal(&req).await;
    assert_eq!(code, "run_limit_reached");
    assert_eq!(detail, "3 commands are already running in this focus");
    app.sync().await;
    assert_eq!(d.invocation_count(), 3, "no process started");
    let audited = refusal_lines(&d);
    assert_eq!(audited.len(), 1);
    assert_eq!(audited[0]["code"], "run_limit_reached");
    assert_eq!(audited[0]["channel"], "ipc");
    assert_eq!(audited[0]["tag"], TAG);
    assert_eq!(audited[0]["gesture"], "modal");
    // Another focus is unaffected.
    let req = app.start(OTHER_TAG, "echo elsewhere", Some(&d.work)).await;
    let id = app.started(&req).await;
    assert_eq!(app.finished(&id).await.output.head, "elsewhere\n");
}

#[tokio::test]
async fn every_refusal_is_answered_with_its_code_and_audited_without_the_command() {
    let d = Daemon::start(&[Peer::App]).await;
    let mut app = d.app().await;
    let bogus_dir = d.work.join("does-not-exist");
    let a_file = d.file("a-file");
    std::fs::write(&a_file, "x").unwrap();
    let too_long = format!("echo TOOLONGMARK\n{}", "#".repeat(64 * 1024));
    let cases: Vec<(&str, String, Option<String>, &str)> = vec![
        ("no-such-focus", "echo hi".into(), None, "unknown_focus"),
        (
            TAG,
            "echo RELCWDMARK".into(),
            Some("relative/dir".into()),
            "invalid_working_directory",
        ),
        (
            TAG,
            "echo MISSINGMARK".into(),
            Some(bogus_dir.display().to_string()),
            "invalid_working_directory",
        ),
        (
            TAG,
            "echo FILEMARK".into(),
            Some(a_file.display().to_string()),
            "invalid_working_directory",
        ),
        (TAG, " \n\t ".into(), None, "empty_command"),
        (TAG, too_long, None, "command_too_long"),
        (
            TAG,
            "aws ecs execute-command --cluster ECSMARK --task t --interactive --command /bin/sh"
                .into(),
            None,
            "remote_shell_command",
        ),
        (
            TAG,
            "aws ssm start-session --target SSMMARK".into(),
            None,
            "remote_shell_command",
        ),
        (
            TAG,
            "echo harmless\naws ssm start-session --target LINE2MARK".into(),
            None,
            "remote_shell_command",
        ),
    ];
    for (tag, script, cwd, want) in &cases {
        let cwd_path = cwd
            .as_deref()
            .map(std::path::Path::new)
            .unwrap_or(d.work.as_path());
        let cwd_path = Some(cwd_path);
        let req = app.start(tag, script, cwd_path).await;
        let (code, detail) = app.refusal(&req).await;
        assert_eq!(&code, want, "for {script:.40?}");
        assert!(!detail.is_empty());
    }
    app.sync().await;
    assert_eq!(d.invocation_count(), 0, "nothing started");
    assert_eq!(d.terminal_count(), 0);
    let audited = refusal_lines(&d);
    assert_eq!(
        audited.len(),
        cases.len(),
        "each refusal is audited: {audited:#?}"
    );
    for (line, (tag, _, _, want)) in audited.iter().zip(&cases) {
        assert_eq!(line["code"], *want);
        assert_eq!(line["channel"], "ipc");
        assert_eq!(line["gesture"], "modal");
        if *tag == TAG {
            assert_eq!(line["tag"], TAG);
        }
    }
    let text = d.audit_text();
    for secret in [
        "RELCWDMARK",
        "MISSINGMARK",
        "FILEMARK",
        "TOOLONGMARK",
        "ECSMARK",
        "SSMMARK",
        "LINE2MARK",
        "relative/dir",
        "does-not-exist",
        "a-file",
    ] {
        assert!(!text.contains(secret), "the audit file mentions {secret}");
    }
}

#[tokio::test]
async fn with_the_audit_log_unavailable_a_start_is_refused_and_nothing_runs() {
    let d = Daemon::start_with(
        &[Peer::App],
        Opts {
            audit_unavailable: true,
            ..Opts::default()
        },
    )
    .await;
    let mut app = d.app().await;
    let req = app.start(TAG, "echo hi", Some(&d.work)).await;
    let (code, _) = app.refusal(&req).await;
    assert_eq!(code, "run_audit_unavailable");
    app.sync().await;
    assert_eq!(d.invocation_count(), 0, "no process was spawned");
    assert!(
        d.terminals.lock().unwrap().runs().snapshot().is_empty(),
        "no run record exists"
    );
    assert_eq!(d.terminal_count(), 0);
    assert!(
        !app.log
            .iter()
            .any(|m| matches!(m, ServerMsg::RunCommandStarted { .. })),
        "no started frame"
    );
}

// ── who may start one: R1-11 ─────────────────────────────────────────────────

#[tokio::test]
async fn an_operator_connection_that_did_not_declare_run_command_ui_cannot_start_a_run() {
    let d = Daemon::start(&[Peer::App]).await;
    let mut app = d.app_without_run_ui().await;
    let req = app.start(TAG, "echo hi", Some(&d.work)).await;
    let (code, _) = app.refusal(&req).await;
    assert_eq!(code, "run_command_forbidden");
    app.sync().await;
    assert_eq!(d.invocation_count(), 0);
    assert!(d.terminals.lock().unwrap().runs().snapshot().is_empty());
    let audited = refusal_lines(&d);
    assert_eq!(audited.len(), 1);
    assert_eq!(audited[0]["code"], "run_command_forbidden");
    assert_eq!(audited[0]["channel"], "ipc");
    assert!(
        !app.log.iter().any(|m| matches!(
            m,
            ServerMsg::RunCommandSnapshotBegin { .. }
                | ServerMsg::RunCommandSnapshotRun { .. }
                | ServerMsg::RunCommandSnapshotEnd { .. }
        )),
        "a connection that did not declare run_command_ui is sent no run snapshot"
    );
}

#[tokio::test]
async fn a_local_process_that_is_not_the_app_is_refused_and_audited_with_its_pid_and_exe() {
    // Connection order: the app, then an agent's script, then a script that
    // claims to be the app and to show runs.
    let d = Daemon::start(&[Peer::App, Peer::Script, Peer::Script]).await;
    let mut app = d.app().await;
    let mut script = d.script().await;
    let mut pretender = d.script_claiming_app_and_run_ui().await;

    for (who, c) in [("plain", &mut script), ("pretender", &mut pretender)] {
        let req = c.start(TAG, "echo SCRIPTCMDMARK", Some(&d.work)).await;
        let (code, detail) = c.refusal(&req).await;
        assert_eq!(code, "run_command_forbidden", "{who}");
        assert!(!detail.is_empty());
        assert!(
            !c.log
                .iter()
                .any(|m| matches!(m, ServerMsg::RunCommandStarted { .. })),
            "{who} was told a run started"
        );
    }
    assert_eq!(d.invocation_count(), 0, "neither started anything");
    assert_eq!(d.terminal_count(), 0);
    let audited = refusal_lines(&d);
    assert_eq!(audited.len(), 2, "{audited:#?}");
    for line in &audited {
        assert_eq!(line["code"], "run_command_forbidden");
        assert_eq!(line["channel"], "ipc");
        assert_eq!(line["tag"], TAG);
        assert_eq!(line["peer_pid"], 4343, "the script's pid");
        assert_eq!(line["peer_exe"], "/usr/bin/python3");
    }
    assert!(!d.audit_text().contains("SCRIPTCMDMARK"));

    // It cannot stop the app's run either (it would have to know its id), and
    // that attempt is audited too.
    let req = app.start(TAG, "sleep 600", Some(&d.work)).await;
    let run_id = app.started(&req).await;
    script.stop(&run_id).await;
    script.sync().await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let record = d.terminals.lock().unwrap().runs().snapshot();
    assert_eq!(record.len(), 1);
    assert!(record[0].outcome.is_none(), "the run is still going");
    let audited = refusal_lines(&d);
    assert_eq!(audited.len(), 3);
    assert_eq!(audited[2]["code"], "run_command_forbidden");
    assert_eq!(audited[2]["peer_pid"], 4343);
    assert!(audited[2]["tag"].is_null());
    assert!(audited[2]["gesture"].is_null());

    // A refusal report from it is ignored: nothing is audited.
    script
        .send(&ClientMsg::RunCommandRefusalReport {
            op: "run".into(),
            channel: "app_control".into(),
        })
        .await;
    script.sync().await;
    assert_eq!(
        refusal_lines(&d).len(),
        3,
        "a non-operator's refusal report is ignored"
    );
    app.stop(&run_id).await;
    app.finished(&run_id).await;
}

#[tokio::test]
async fn every_run_frame_from_a_tcp_peer_is_refused_before_dispatch_and_audited_as_tcp() {
    let d = Daemon::start(&[Peer::App]).await;
    let mut tcp = d.tcp().await;
    tcp.send(&ClientMsg::RunCommandStart {
        client_request_id: "tcp-1".into(),
        tag: TAG.into(),
        script: "echo TCPCMDMARK".into(),
        cwd: Some(d.work.display().to_string()),
        gesture: RunGesture::CmdRun,
        source: Default::default(),
    })
    .await;
    tcp.send(&ClientMsg::RunCommandStop {
        run_id: "whatever".into(),
    })
    .await;
    tcp.send(&ClientMsg::RunCommandRefusalReport {
        op: "run".into(),
        channel: "app_control".into(),
    })
    .await;
    tcp.sync().await;
    assert_eq!(
        secure_refusals(&tcp.log),
        3,
        "each of the three frames is answered requires_secure_connection: {}",
        tcp.summary()
    );
    assert!(
        !tcp.log.iter().any(is_run_frame),
        "a TCP peer is sent no run frame at all: {}",
        tcp.summary()
    );
    assert_eq!(d.invocation_count(), 0);
    assert!(d.terminals.lock().unwrap().runs().snapshot().is_empty());
    let audited = refusal_lines(&d);
    assert_eq!(audited.len(), 3, "{audited:#?}");
    for line in &audited {
        assert_eq!(line["channel"], "tcp");
        assert_eq!(line["code"], "requires_secure_connection");
    }
    assert_eq!(audited[0]["tag"], TAG);
    assert_eq!(audited[0]["gesture"], "cmd_run");
    assert!(
        !d.audit_text().contains("TCPCMDMARK"),
        "the command is never recorded"
    );
}

// ── R1-12: refusal reports from the app ──────────────────────────────────────

#[tokio::test]
async fn the_app_reports_a_gesture_its_person_only_gate_refused_and_it_is_audited() {
    let d = Daemon::start(&[Peer::App]).await;
    let mut app = d.app().await;
    for op in ["run", "menu", "stop", "bogus", "RUN", ""] {
        app.send(&ClientMsg::RunCommandRefusalReport {
            op: op.into(),
            channel: "app_control".into(),
        })
        .await;
    }
    app.sync().await;
    let audited = refusal_lines(&d);
    let codes: Vec<&str> = audited
        .iter()
        .map(|l| l["code"].as_str().unwrap())
        .collect();
    assert_eq!(
        codes,
        [
            "person_only_gate_run",
            "person_only_gate_menu",
            "person_only_gate_stop"
        ],
        "only run, menu and stop are audited; any other op is ignored"
    );
    for line in &audited {
        assert_eq!(line["channel"], "app_control");
    }
    assert_eq!(d.invocation_count(), 0);
}

#[tokio::test]
async fn refusal_reports_share_the_existing_budget_then_are_counted_not_written() {
    let d = Daemon::start(&[Peer::App]).await;
    let mut app = d.app().await;
    let flood = MAX_REFUSALS_PER_WINDOW as usize + 30;
    for _ in 0..flood {
        app.send(&ClientMsg::RunCommandRefusalReport {
            op: "run".into(),
            channel: "app_control".into(),
        })
        .await;
    }
    app.sync().await;
    let audit = d.audit();
    let written = audit
        .iter()
        .filter(|l| l["event"] == "run_refused" && l["channel"] == "app_control")
        .count();
    assert_eq!(written, MAX_REFUSALS_PER_WINDOW as usize);
    let limits = audit
        .iter()
        .filter(|l| l["event"] == "refusal_limit_reached" && l["channel"] == "app_control")
        .count();
    assert_eq!(limits, 1, "the cap itself is audited once");
}

// ── R1-13: the session is never told ─────────────────────────────────────────

#[tokio::test]
async fn the_session_in_the_focus_receives_nothing_about_a_run() {
    let d = Daemon::start(&[Peer::App]).await;
    let stdin_log = d.file("session-stdin.log");
    d.session_mgr
        .lock()
        .unwrap()
        .spawn_program_for_test(
            TAG,
            "/bin/sh".into(),
            vec!["-c".into(), format!("cat > '{}'", stdin_log.display())],
        )
        .expect("spawn the stub session");
    tokio::time::sleep(Duration::from_millis(300)).await;
    let before = std::fs::read(&stdin_log).unwrap_or_default();

    let mut app = d.app().await;
    let (_, fin) = app
        .run(
            "echo SESSIONPROBE-output; echo SESSIONPROBE-err >&2",
            Some(&d.work),
        )
        .await;
    assert_eq!(fin.outcome, RunOutcome::Exit);
    let req = app.start(TAG, "false", Some(&d.work)).await;
    let id = app.started(&req).await;
    app.finished(&id).await;
    tokio::time::sleep(Duration::from_millis(500)).await;

    let after = std::fs::read(&stdin_log).unwrap_or_default();
    assert_eq!(after, before, "a byte reached the session's stdin");
    assert!(!find_sub(&after, b"SESSIONPROBE"));
    assert!(
        d.session_mgr
            .lock()
            .unwrap()
            .queued_typed_texts(TAG)
            .is_empty(),
        "nothing is queued for the focus"
    );
}

// ── R1-17: what is kept, and what goes ───────────────────────────────────────

#[tokio::test]
async fn at_most_twenty_finished_records_are_kept_per_focus() {
    let d = Daemon::start_with(
        &[Peer::App],
        Opts {
            limits: RunLimits {
                kept_per_focus: 20,
                ..quick_limits()
            },
            ..Opts::default()
        },
    )
    .await;
    let mut app = d.app().await;
    let mut ids = Vec::new();
    for _ in 0..22 {
        let (id, _) = app.run("true", Some(&d.work)).await;
        ids.push(id);
    }
    let kept: Vec<String> = d
        .terminals
        .lock()
        .unwrap()
        .runs()
        .snapshot()
        .into_iter()
        .map(|r| r.run_id)
        .collect();
    assert_eq!(kept, ids[2..], "the oldest two were dropped");
}

#[tokio::test]
async fn finished_records_go_with_the_last_ui_connection_and_a_running_one_stays_for_the_next() {
    let d = Daemon::start(&[Peer::App, Peer::App, Peer::App]).await;
    let mut app1 = d.app().await;
    let (finished_id, _) = app1
        .run("echo finished-while-connected", Some(&d.work))
        .await;
    let gate = d.file("go");
    let req = app1
        .start(
            TAG,
            &format!(
                "echo early\nwhile [ ! -e '{}' ]; do sleep 0.05; done\necho late\nsleep 600",
                gate.display()
            ),
            Some(&d.work),
        )
        .await;
    let running_id = app1.started(&req).await;
    app1.wait_since(0, "early output", |m| {
        matches!(m, ServerMsg::RunCommandOutput { run_id, text, .. } if *run_id == running_id && text.contains("early"))
    })
    .await;

    // A second connection is told of everything, once, as it connects.
    let mut app2 = d.app().await;
    let runs = app2.snapshot_since(0).await;
    assert_eq!(runs.len(), 2, "{runs:?}");
    let finished = runs.iter().find(|r| r.run_id == finished_id).unwrap();
    assert_eq!(finished.outcome, Some(RunOutcome::Exit));
    assert_eq!(finished.output.head, "finished-while-connected\n");
    let running = runs.iter().find(|r| r.run_id == running_id).unwrap();
    assert!(running.outcome.is_none());
    assert!(running.output.head.contains("early"));

    // One of two going away drops nothing.
    drop(app1);
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(d.terminals.lock().unwrap().runs().snapshot().len(), 2);

    // The last one going away drops the finished record, not the running one.
    drop(app2);
    eventually("the finished record to be dropped", || {
        d.terminals.lock().unwrap().runs().snapshot().len() == 1
    })
    .await;
    let mut app3 = d.app().await;
    let runs = app3.snapshot_since(0).await;
    assert_eq!(runs.len(), 1, "{runs:?}");
    assert_eq!(runs[0].run_id, running_id);
    assert!(runs[0].outcome.is_none(), "it is still running");
    assert!(
        runs[0].output.head.contains("early"),
        "with its output so far"
    );
    assert!(!runs[0].output.head.contains("late"));

    // It keeps running, and what it prints now reaches the new connection.
    std::fs::write(&gate, "").unwrap();
    app3.wait_since(0, "late output", |m| {
        matches!(m, ServerMsg::RunCommandOutput { run_id, text, .. } if *run_id == running_id && text.contains("late"))
    })
    .await;
    assert!(!app3.live_text(&running_id).contains("early"));
    app3.stop(&running_id).await;
    assert_eq!(
        app3.finished(&running_id).await.outcome,
        RunOutcome::Stopped
    );
}

#[tokio::test]
async fn declaring_run_command_ui_later_enables_runs_and_withdrawing_it_disables_them() {
    let d = Daemon::start(&[Peer::App]).await;
    let mut app = d.unix(vec![], Some("mac_app"), &["terminal_ui"]).await;
    assert!(app.nonce.is_some());
    let req = app.start(TAG, "echo before", Some(&d.work)).await;
    assert_eq!(app.refusal(&req).await.0, "run_command_forbidden");

    // A later Subscribe declares it: a snapshot arrives and a run works.
    let from = app.mark();
    app.subscribe(vec![], &["terminal_ui", RUN_UI]).await;
    assert!(app.snapshot_since(from).await.is_empty());
    let (_, fin) = app.run("echo after", Some(&d.work)).await;
    assert_eq!(fin.output.head, "after\n");

    // Withdrawing it ends both: no more frames, no more starts.
    app.subscribe(vec![], &["terminal_ui"]).await;
    let from = app.mark();
    let req = app.start(TAG, "echo again", Some(&d.work)).await;
    assert_eq!(app.refusal(&req).await.0, "run_command_forbidden");
    app.sync().await;
    assert!(
        !app.log[from..]
            .iter()
            .any(|m| matches!(m, ServerMsg::RunCommandStarted { .. })),
        "no started frame after withdrawing run_command_ui"
    );
}

#[tokio::test]
async fn daemon_shutdown_leaves_no_run_process_alive() {
    let d = Daemon::start(&[Peer::App]).await;
    let mut app = d.app().await;
    let polite = d.file("polite.pid");
    let stubborn = d.file("stubborn.pid");
    app.start(
        TAG,
        &format!("sleep 600 &\necho $! > '{}'\nwait", polite.display()),
        Some(&d.work),
    )
    .await;
    app.start(
        TAG,
        &format!(
            "trap '' HUP INT TERM\nsleep 600 &\necho $! > '{}'\nwait",
            stubborn.display()
        ),
        Some(&d.work),
    )
    .await;
    eventually("both sleepers", || {
        pid_from(&polite).is_some() && pid_from(&stubborn).is_some()
    })
    .await;
    let pids = [pid_from(&polite).unwrap(), pid_from(&stubborn).unwrap()];
    assert!(pids.iter().all(|p| alive(*p)));

    d.terminals.lock().unwrap().shutdown();

    // `shutdown` returns once each shell is reaped; SIGKILL has been sent to
    // the whole group by then, but `kill` returns before a group member has
    // finished exiting, so an orphaned child can still be on its way out for
    // a few milliseconds. Wait a bounded time: a process that really survived
    // the shutdown still fails here.
    eventually(
        "the runs' processes to die after the daemon's shutdown",
        || pids.iter().all(|p| !alive(*p)),
    )
    .await;
    // And a stopping daemon starts nothing new.
    let req = app.start(TAG, "echo late", Some(&d.work)).await;
    assert_eq!(app.refusal(&req).await.0, "shutting_down");
}

#[tokio::test]
async fn a_run_is_audited_started_then_finished_with_counts_and_a_digest_only() {
    let d = Daemon::start(&[Peer::App]).await;
    let mut app = d.app().await;
    let script = "echo OUTPUTMARK-$((6*7))\necho more";
    let (id, fin) = app.run(script, Some(&d.work)).await;
    assert!(fin.output.head.contains("OUTPUTMARK-42"));
    let lines = d
        .wait_audit("run_finished", 1, |l| l["event"] == "run_finished")
        .await;
    let audit = d.audit();
    let started = audit.iter().find(|l| l["event"] == "run_started").unwrap();
    assert_eq!(started["run_id"], id.as_str());
    assert_eq!(started["tag"], TAG);
    assert_eq!(started["gesture"], "modal");
    assert_eq!(started["source"], "typed");
    assert_eq!(started["bytes"], script.len());
    assert_eq!(started["lines"], 2);
    let hex = started["sha256"].as_str().unwrap();
    assert_eq!(hex.len(), 64);
    assert!(hex.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f')));
    assert_eq!(lines[0]["run_id"], id.as_str());
    assert_eq!(lines[0]["outcome"], "exit");
    assert_eq!(lines[0]["exit_code"], 0);
    assert_eq!(lines[0]["output_lines"], 2);
    assert_eq!(lines[0]["output_bytes"], "OUTPUTMARK-42\nmore\n".len());
    let text = d.audit_text();
    for secret in ["OUTPUTMARK", "echo", d.work.to_str().unwrap()] {
        assert!(!text.contains(secret), "the audit file mentions {secret:?}");
    }
}

#[tokio::test]
async fn a_second_ui_connection_gets_the_same_run_frames_as_the_first() {
    let d = Daemon::start(&[Peer::App, Peer::App]).await;
    let mut app1 = d.app().await;
    let mut app2 = d.app().await;
    let (id, fin) = app1.run("echo for-everyone", Some(&d.work)).await;
    let second = app2.finished(&id).await;
    assert_eq!(second.output, fin.output);
    assert!(app2
        .log
        .iter()
        .any(|m| matches!(m, ServerMsg::RunCommandStarted { run_id, .. } if *run_id == id)));
    // The connection that did not start it still gets no `run_command_refused`
    // (that answers one request, to the sender only).
    assert!(!app2
        .log
        .iter()
        .any(|m| matches!(m, ServerMsg::RunCommandRefused { .. })));
}

// ── the remote-shell refusal: a reminder, matched across a continuation ──────

/// `aws ecs execute-command` over two lines, built from pieces so this file
/// never holds the whole command on one line.
fn split_ecs_command() -> String {
    let (service, verb) = ("aws ecs", "execute");
    format!("{service} \\\n{verb}-command --cluster c --task t --interactive --command /bin/sh")
}

#[tokio::test]
async fn a_remote_shell_command_split_by_a_backslash_continuation_is_refused_and_nothing_starts() {
    let d = Daemon::start(&[Peer::App]).await;
    let mut app = d.app().await;
    let req = app.start(TAG, &split_ecs_command(), Some(&d.work)).await;
    let (code, detail) = app.refusal(&req).await;
    assert_eq!(code, "remote_shell_command");
    let detail = detail.to_lowercase();
    assert!(detail.contains("reminder"), "{detail}");
    assert!(detail.contains("not a security control"), "{detail}");
    app.sync().await;
    assert_eq!(d.invocation_count(), 0, "nothing started");
    assert!(d.terminals.lock().unwrap().runs().snapshot().is_empty());
    let audited = refusal_lines(&d);
    assert_eq!(audited.len(), 1);
    assert_eq!(audited[0]["code"], "remote_shell_command");
}

#[tokio::test]
async fn ssh_and_docker_exec_are_started_the_remote_shell_check_is_a_guard_rail() {
    let d = Daemon::start(&[Peer::App]).await;
    let mut app = d.app().await;
    // Functions stand in for the programs, so nothing leaves the machine.
    let (_, fin) = app
        .run(
            "ssh() { echo \"would ssh $*\"; }\nssh prod-host\ndocker() { echo \"would docker $*\"; }\ndocker exec -it web sh",
            Some(&d.work),
        )
        .await;
    assert_eq!(fin.outcome, RunOutcome::Exit);
    assert_eq!(
        fin.output.head,
        "would ssh prod-host\nwould docker exec -it web sh\n"
    );
}

// ── Stop is for the connection that declared run_command_ui ──────────────────

#[tokio::test]
async fn a_stop_from_an_operator_connection_that_did_not_declare_run_command_ui_does_nothing() {
    let d = Daemon::start(&[Peer::App, Peer::App]).await;
    let mut viewer = d.app().await;
    let mut other = d.app_without_run_ui().await;
    let req = viewer.start(TAG, "echo up\nsleep 600", Some(&d.work)).await;
    let id = viewer.started(&req).await;
    viewer
        .wait_since(0, "the run's first output", |m| {
            matches!(m, ServerMsg::RunCommandOutput { run_id, text, .. } if *run_id == id && text.contains("up"))
        })
        .await;

    other.stop(&id).await;
    other.sync().await;
    viewer.settle_ms(800).await;
    assert!(
        !viewer
            .log
            .iter()
            .any(|m| matches!(m, ServerMsg::RunCommandFinished { .. })),
        "the run was stopped by a connection that did not declare run_command_ui"
    );
    let records = d.terminals.lock().unwrap().runs().snapshot();
    assert_eq!(records.len(), 1);
    assert!(records[0].outcome.is_none(), "it keeps running");

    // The connection that declared it can stop it.
    viewer.stop(&id).await;
    assert_eq!(viewer.finished(&id).await.outcome, RunOutcome::Stopped);
}

// ── refusal reports and budgets ──────────────────────────────────────────────

async fn report(app: &mut Unix, op: &str, channel: &str, times: usize) {
    for _ in 0..times {
        app.send(&ClientMsg::RunCommandRefusalReport {
            op: op.into(),
            channel: channel.into(),
        })
        .await;
    }
}

fn written(d: &Daemon, code: &str, channel: &str) -> usize {
    d.audit()
        .iter()
        .filter(|l| l["event"] == "run_refused" && l["code"] == code && l["channel"] == channel)
        .count()
}

#[tokio::test]
async fn a_refusal_report_naming_another_channel_is_audited_as_app_control() {
    let d = Daemon::start(&[Peer::App]).await;
    let mut app = d.app().await;
    for channel in ["tcp", "mcp", "ipc", "app_control", "nonsense"] {
        report(&mut app, "run", channel, 1).await;
    }
    app.sync().await;
    assert_eq!(
        written(&d, "person_only_gate_run", "app_control"),
        5,
        "every report is the app's own: audited app_control whatever channel it names"
    );
    for other in ["tcp", "mcp", "ipc"] {
        assert_eq!(
            written(&d, "person_only_gate_run", other),
            0,
            "a report must not be audited as {other}"
        );
    }
}

#[tokio::test]
async fn neither_a_flood_of_other_peers_refusals_nor_of_reports_hides_the_apps_own_refusal() {
    let d = Daemon::start(&[Peer::App, Peer::Script]).await;
    let mut app = d.app().await;
    let mut script = d.script().await;
    let flood = MAX_REFUSALS_PER_WINDOW as usize + 30;

    // A local process that is not the app is refused over and over.
    for _ in 0..flood {
        script.start(TAG, "echo hi", Some(&d.work)).await;
    }
    script.sync().await;
    assert_eq!(
        written(&d, "run_command_forbidden", "ipc"),
        MAX_REFUSALS_PER_WINDOW as usize,
        "its refusals are capped"
    );

    // The app's own refused start is still written.
    let req = app.start(TAG, "  ", Some(&d.work)).await;
    assert_eq!(app.refusal(&req).await.0, "empty_command");
    app.sync().await;
    assert_eq!(
        written(&d, "empty_command", "ipc"),
        1,
        "the flood from the other peer did not use up the app's budget"
    );

    // Reports that name the ipc channel do not use it up either.
    report(&mut app, "run", "ipc", flood).await;
    app.sync().await;
    assert_eq!(
        written(&d, "person_only_gate_run", "app_control"),
        MAX_REFUSALS_PER_WINDOW as usize,
        "reports are capped in their own budget"
    );
    assert_eq!(written(&d, "person_only_gate_run", "ipc"), 0);
    let req = app.start(TAG, "\n", Some(&d.work)).await;
    assert_eq!(app.refusal(&req).await.0, "empty_command");
    app.sync().await;
    assert_eq!(
        written(&d, "empty_command", "ipc"),
        2,
        "the app's refusal is written after a flood of reports"
    );
}
