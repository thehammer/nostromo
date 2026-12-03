//! Run Command and a peer that stops being the verified app.
//!
//! A start or a stop re-inspects the peer (code signing) first, like opening
//! and closing a terminal. When that check fails the connection loses its
//! operator capability for good, and from then on:
//!
//! * the start or stop is answered as any non-operator peer is (a start is
//!   refused `run_command_forbidden`, audited `run_refused`) and nothing
//!   happens: no process is spawned, a running run is not stopped;
//! * no run frame is written to that connection any more, not even one that
//!   was already queued for it when the check failed (a run's output is the
//!   app's alone).
//!
//! The verifier is the rig's `SwitchVerifier`: every connection passes its
//! re-inspection until a test makes one fail (or hold, to freeze the daemon
//! inside the check while the run goes on producing frames).

use std::time::Duration;

use nostromo::ipc::peer_verify::testing::app_info;
use nostromo::ipc::protocol::{RunOutcome, ServerMsg};
use serde_json::Value;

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

/// The number the counting script last wrote (the file is rewritten in place,
/// so a read can catch it empty: try again).
async fn counted(path: &std::path::Path) -> u32 {
    for _ in 0..100 {
        if let Some(n) = std::fs::read_to_string(path)
            .ok()
            .and_then(|t| t.trim().parse::<u32>().ok())
        {
            return n;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the script never wrote a count to {path:?}");
}

/// The pid `Peer::App` connections are accepted with.
fn app_pid() -> i32 {
    app_info().pid
}

// ── a start from a peer that fails the re-check ──────────────────────────────

#[tokio::test]
async fn a_start_from_a_connection_that_fails_the_re_check_is_refused_and_spawns_nothing() {
    let d = Daemon::start(&[Peer::App]).await;
    let mut app = d.app().await;
    // The connection was accepted and works: setup passed its check.
    let (_, fin) = app.run("echo before", Some(&d.work)).await;
    assert_eq!(fin.output.head, "before\n");
    let started_before = d.invocation_count();

    d.verifier.fail(app_pid());
    let marker_file = d.file("spawned-by-the-revoked-start");
    let req = app
        .start(
            TAG,
            &format!("touch '{}'\necho SHOULDNOTRUN", marker_file.display()),
            Some(&d.work),
        )
        .await;
    let (code, detail) = app.refusal(&req).await;
    assert_eq!(code, "run_command_forbidden");
    assert!(!detail.is_empty());
    app.sync().await;
    tokio::time::sleep(Duration::from_millis(400)).await;

    assert!(!marker_file.exists(), "the script of the refused start ran");
    assert_eq!(
        d.invocation_count(),
        started_before,
        "no process was spawned for the refused start"
    );
    // (The revoked connection was the last one, so the earlier run's record
    // went with it; the point is that the refused start left none.)
    assert!(
        d.terminals
            .lock()
            .unwrap()
            .runs()
            .snapshot()
            .iter()
            .all(|r| !r.script.contains("SHOULDNOTRUN")),
        "the refused start has a run record"
    );
    let audit = d.audit();
    assert_eq!(
        audit.iter().filter(|l| l["event"] == "run_started").count(),
        1,
        "only the earlier run was audited as started: {audit:#?}"
    );
    let refused = refusal_lines(&d);
    assert_eq!(refused.len(), 1, "{refused:#?}");
    assert_eq!(refused[0]["code"], "run_command_forbidden");
    assert_eq!(refused[0]["channel"], "ipc");
    assert!(
        !d.audit_text().contains("SHOULDNOTRUN"),
        "the command is never audited"
    );
    assert!(
        !app.log.iter().any(|m| matches!(
            m,
            ServerMsg::RunCommandStarted { client_request_id: Some(id), .. } if *id == req
        )),
        "the refused start was announced as started"
    );
}

#[tokio::test]
async fn once_the_re_check_failed_the_connection_stays_refused_even_if_the_peer_looks_right_again()
{
    let d = Daemon::start(&[Peer::App]).await;
    let mut app = d.app().await;
    d.verifier.fail(app_pid());
    let first = app.start(TAG, "echo one", Some(&d.work)).await;
    assert_eq!(app.refusal(&first).await.0, "run_command_forbidden");

    // The revocation is for good (a process that took over the socket gets
    // nothing back by looking right later).
    d.verifier.pass(app_pid());
    let second = app.start(TAG, "echo two", Some(&d.work)).await;
    assert_eq!(app.refusal(&second).await.0, "run_command_forbidden");
    app.sync().await;
    assert_eq!(d.invocation_count(), 0);
}

// ── a stop from a peer that fails the re-check ───────────────────────────────

#[tokio::test]
async fn a_stop_from_a_connection_that_fails_the_re_check_does_not_stop_the_run() {
    // The second app (another process) is the control: it can stop the run.
    let d = Daemon::start(&[Peer::App, Peer::AppPid(5151)]).await;
    let mut app = d.app().await;
    let mut other = d.app().await;
    let req = app.start(TAG, "echo up\nsleep 600", Some(&d.work)).await;
    let id = app.started(&req).await;
    app.wait_since(0, "the run's first output", |m| {
        matches!(m, ServerMsg::RunCommandOutput { run_id, text, .. } if *run_id == id && text.contains("up"))
    })
    .await;

    d.verifier.fail(app_pid());
    app.stop(&id).await;
    app.sync().await;
    app.settle_ms(800).await;
    other.settle_ms(100).await;

    let record = d.terminals.lock().unwrap().runs().snapshot();
    assert_eq!(record.len(), 1);
    assert!(
        record[0].outcome.is_none(),
        "the run was stopped by a connection that failed its check: {:?}",
        record[0].outcome
    );
    assert!(
        !other
            .log
            .iter()
            .any(|m| matches!(m, ServerMsg::RunCommandFinished { .. })),
        "a finished frame reached the other connection"
    );
    let refused = refusal_lines(&d);
    assert_eq!(refused.len(), 1, "{refused:#?}");
    assert_eq!(refused[0]["code"], "run_command_forbidden");

    // The capability is gone for good: a later start is refused too.
    d.verifier.pass(app_pid());
    let again = app.start(TAG, "echo again", Some(&d.work)).await;
    assert_eq!(app.refusal(&again).await.0, "run_command_forbidden");

    // Control: it was stoppable, by a connection that still passes.
    other.stop(&id).await;
    assert_eq!(other.finished(&id).await.outcome, RunOutcome::Stopped);
}

// ── frames already queued when the re-check fails ────────────────────────────

#[tokio::test]
async fn run_frames_queued_for_a_connection_when_its_re_check_fails_are_never_written() {
    let d = Daemon::start(&[Peer::App]).await;
    let mut app = d.app().await;
    let marker = format!("QUEUEDMARK-{}", uuid::Uuid::new_v4());
    let counter = d.file("count");
    // One line with the marker every 20 ms for 12 s, counting in a file.
    let script = format!(
        "i=0\nwhile [ $i -lt 600 ]; do echo \"{marker} $i\"; echo $i > '{}'; i=$((i+1)); sleep 0.02; done",
        counter.display()
    );
    let req = app.start(TAG, &script, Some(&d.work)).await;
    let id = app.started(&req).await;
    app.wait_since(0, "the marker, before the revoke", |m| {
        matches!(m, ServerMsg::RunCommandOutput { run_id, text, .. } if *run_id == id && text.contains(&marker))
    })
    .await;

    // Freeze the daemon inside the re-check of the next stop, then make the
    // check fail when it is let go.
    d.verifier.hold(app_pid());
    d.verifier.fail(app_pid());
    app.stop("no-such-run").await;
    eventually("the daemon to be inside the re-check", || {
        d.verifier.blocked() == 1
    })
    .await;
    // What was written before the daemon stopped reading arrives; nothing more
    // can be written to this connection while the check is pending.
    app.settle_ms(400).await;
    let revoke_at = app.mark();
    let printed_when_frozen = counted(&counter).await;

    // The run keeps printing: its frames pile up behind the frozen check.
    tokio::time::sleep(Duration::from_millis(900)).await;
    let printed_after_hold = counted(&counter).await;
    assert!(
        printed_after_hold >= printed_when_frozen + 10,
        "the run should have printed while the check was pending ({printed_when_frozen} -> {printed_after_hold})"
    );

    d.verifier.release(app_pid());
    app.sync().await;
    app.settle_ms(500).await;

    assert!(
        app.log[..revoke_at].iter().any(|m| matches!(
            m,
            ServerMsg::RunCommandOutput { text, .. } if text.contains(&marker)
        )),
        "the output was delivered while the connection was the operator's"
    );
    let after: Vec<&ServerMsg> = app.log[revoke_at..]
        .iter()
        .filter(|m| is_run_frame(m))
        .collect();
    assert!(
        after.is_empty(),
        "run frames were written after the re-check failed: {after:?}"
    );
    for raw in &app.raw[revoke_at..] {
        assert!(
            !contains(raw, &marker),
            "text of the run was written to the revoked connection: {}",
            &raw[..raw.len().min(200)]
        );
    }
    // And it is refused from here on, like any other local peer.
    let again = app.start(TAG, "echo no", Some(&d.work)).await;
    assert_eq!(app.refusal(&again).await.0, "run_command_forbidden");
}
