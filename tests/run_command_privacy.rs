//! The privacy proof of Run Command: what a command prints reaches the
//! connection that started it and nothing else.
//!
//! A command's script, directory and output are the operator's own. One run
//! prints a unique canary on stdout **and** stderr (assembled at run time, so
//! the literal canary is not in the script text) while all of these are
//! attached at once:
//!
//! 1. the verified operator connection that started it (`run_command_ui`):
//!    the only one that may see the canary;
//! 2. a second verified operator connection that did not declare `run_command_ui`;
//! 3. a plain local peer, and one that merely claims to be the app, and a
//!    verified app connection whose capability was revoked by a failed
//!    re-check (the queued-frames case is `tests/run_command_revoked.rs`);
//! 4. a TCP peer;
//! 5. a paired phone over the WebSocket listener;
//! 6. a live session in the same focus (a stub whose stdin is captured);
//! 7. a subscriber on the daemon's broadcast channel;
//! 8. the activity store;
//! 9. a TRACE-level capture of every log line, installed as the process-wide
//!    default so the runner's std threads are captured too;
//! 10. the audit file.
//!
//! A satellite uplink is not attached for real (it needs a crafted uplink
//! protocol client and receives only device administration whatever it is
//! sent); `every_run_frame_is_local_only_and_withheld_from_every_network_trust`
//! covers `PeerTrust::Satellite` at every level, `Paired`, `Routed` and `Tcp`
//! through the daemon's own gate.
//!
//! Each `#[test]` below re-runs the same scenario and asserts one slice of it,
//! so a failure names the channel that leaked.

use std::time::Duration;

use nostromo::ipc::devices::{DeviceKind, SatelliteAdmin};
use nostromo::ipc::peer::{
    classify_server_msg, may_receive, outbound, PeerTrust, SensitiveTags, ServerClass,
};
use nostromo::ipc::protocol::{
    ClientMsg, RunGesture, RunInfoWire, RunOutcome, RunOutputWire, RunSource, ServerMsg,
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::sync::broadcast::error::TryRecvError;

#[path = "support/run_rig.rs"]
mod rig;
#[path = "support/ws_rig.rs"]
mod ws;
use rig::*;

/// The pid the revoked connection is accepted with (the others share the
/// app's own).
const REVOKED_PID: i32 = 9001;

/// Everything one run left behind, and where.
struct Observed {
    d: Daemon,
    /// What the command prints (once on stdout, once on stderr).
    canary: String,
    /// The unique part of the canary.
    canary_id: String,
    /// A marker that is in the script text only.
    script_mark: String,
    script: String,
    run_id: String,
    fin: Fin,
    starter: Unix,
    nonui: Unix,
    plain: Unix,
    pretender: Unix,
    /// A verified app connection that declared `run_command_ui` and then
    /// failed its re-check; `revoked_at` is where its log stood after that.
    revoked: Unix,
    revoked_at: usize,
    tcp: Tcp,
    paired: ws::Conn,
    /// The JSON of every frame on the daemon's broadcast channel from before
    /// the run to a fence frame sent after it.
    broadcast: Vec<String>,
    stdin_log: std::path::PathBuf,
    stdin_before: Vec<u8>,
    stdin_after: Vec<u8>,
}

impl Observed {
    /// Text that must be only where the starting connection is: the output,
    /// the command and where it ran. (The starter legitimately sees all three.)
    fn secrets(&self) -> Vec<String> {
        vec![
            self.canary.clone(),
            self.canary_id.clone(),
            self.script_mark.clone(),
            self.d.work.display().to_string(),
        ]
    }

    fn assert_clean(&self, who: &str, raw: &[String]) {
        for secret in self.secrets() {
            for frame in raw {
                assert!(
                    !contains(frame, &secret),
                    "{who} was sent text of the run ({secret:?}): {}",
                    &frame[..frame.len().min(300)]
                );
            }
        }
    }
}

fn paired_phone(d: &Daemon) -> String {
    d.registry
        .as_ref()
        .expect("a daemon with a WebSocket listener")
        .redeem("Test phone", DeviceKind::Iphone, None, None)
        .expect("mint a device")
        .token
}

async fn connect_paired(d: &Daemon) -> ws::Conn {
    let token = paired_phone(d);
    let mut conn = ws::Conn::ws(d.ws_port.unwrap(), Some(&token)).await;
    conn.handshake(&[], vec![], false).await;
    conn
}

/// Connect everyone, run the canary command once, wait until everything that
/// was going to arrive has.
async fn scenario() -> Observed {
    ws::install_log_capture();
    // Peers in connect order: the starter, a second app, two plain processes,
    // and an app that will fail its re-check.
    let d = Daemon::start_with(
        &[
            Peer::App,
            Peer::App,
            Peer::Script,
            Peer::Script,
            Peer::AppPid(REVOKED_PID),
        ],
        Opts {
            ws: true,
            ..Opts::default()
        },
    )
    .await;
    let mut starter = d.app().await;
    let mut nonui = d.app_without_run_ui().await;
    let mut plain = d.script().await;
    let mut pretender = d.script_claiming_app_and_run_ui().await;
    // The verified app, declaring `run_command_ui`, until it fails the check
    // the daemon makes before acting on a start or stop: its capability is
    // revoked, and it must see nothing of what runs from then on.
    let mut revoked = d.app().await;
    d.verifier.fail(REVOKED_PID);
    revoked.stop("no-such-run").await;
    revoked.sync().await;
    let revoked_at = revoked.mark();
    let mut tcp = d.tcp().await;
    let mut paired = connect_paired(&d).await;
    let mut broadcast_rx = d.server.tx.subscribe();

    // A live session in the same focus, its stdin captured.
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
    let stdin_before = std::fs::read(&stdin_log).unwrap_or_default();

    let canary_id = uuid::Uuid::new_v4().to_string();
    let canary = format!("RUNCANARY-{canary_id}");
    let script_mark = format!("SCRIPTMARK-{}", uuid::Uuid::new_v4());
    // Built at run time from two pieces: the script never holds the canary.
    let (first, second) = canary.split_at(6);
    let script = format!(
        "# {script_mark}\nA='{first}'\nB='{second}'\nprintf '%s%s\\n' \"$A\" \"$B\"\nprintf '%s%s\\n' \"$A\" \"$B\" >&2"
    );
    assert!(!script.contains(&canary));
    assert!(!script.contains("RUNCANARY"));

    let (run_id, fin) = starter.run(&script, Some(&d.work)).await;

    // Let everything that was going to arrive arrive: each connection's own
    // Ping/Pong comes after any run frame queued for it, and a fence frame on
    // the broadcast channel follows everything broadcast so far.
    nonui.sync().await;
    plain.sync().await;
    pretender.sync().await;
    tcp.sync().await;
    paired.sync().await;
    d.server.broadcast(ServerMsg::Pong);
    let mut broadcast = Vec::new();
    loop {
        let msg = tokio::time::timeout(WAIT, broadcast_rx.recv())
            .await
            .expect("the fence frame on the broadcast channel")
            .expect("the broadcast channel is open");
        let is_fence = matches!(msg, ServerMsg::Pong);
        broadcast.push(serde_json::to_string(&msg).unwrap());
        if is_fence {
            break;
        }
    }
    loop {
        match broadcast_rx.try_recv() {
            Ok(m) => broadcast.push(serde_json::to_string(&m).unwrap()),
            Err(TryRecvError::Lagged(_)) => continue,
            Err(_) => break,
        }
    }
    revoked.sync().await;
    for c in [&mut nonui, &mut plain, &mut pretender, &mut revoked] {
        c.settle_ms(150).await;
    }
    tcp.settle_ms(150).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let stdin_after = std::fs::read(&stdin_log).unwrap_or_default();

    Observed {
        d,
        canary,
        canary_id,
        script_mark,
        script,
        run_id,
        fin,
        starter,
        nonui,
        plain,
        pretender,
        revoked,
        revoked_at,
        tcp,
        paired,
        broadcast,
        stdin_log,
        stdin_before,
        stdin_after,
    }
}

fn sha256_hex(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

// ── the connection that started it ───────────────────────────────────────────

#[tokio::test]
async fn the_starting_connection_receives_the_output_on_both_streams_and_the_command() {
    let o = scenario().await;
    assert_eq!(o.fin.outcome, RunOutcome::Exit);
    let text = format!("{}{}", o.fin.output.head, o.fin.output.tail);
    assert_eq!(
        text,
        format!("{}\n{}\n", o.canary, o.canary),
        "the canary, printed once on stdout and once on stderr"
    );
    let started = o
        .starter
        .log
        .iter()
        .find_map(|m| match m {
            ServerMsg::RunCommandStarted {
                run_id,
                script,
                cwd,
                ..
            } if *run_id == o.run_id => Some((script.clone(), cwd.clone())),
            _ => None,
        })
        .expect("the starter is told the run started");
    assert_eq!(started.0, o.script);
    assert_eq!(started.1, o.d.work.display().to_string());
    assert!(
        o.starter.raw.iter().any(|r| contains(r, &o.canary)),
        "the canary must reach the starting connection"
    );
}

// ── network peers (guard: a run frame is classified `LocalOnly`) ─────────────

#[tokio::test]
async fn a_network_peer_never_receives_a_run_frame() {
    let o = scenario().await;
    for (who, frames, raw) in [
        (
            "the TCP peer",
            o.tcp.log.iter().collect::<Vec<_>>(),
            &o.tcp.raw,
        ),
        (
            "the paired phone",
            o.paired.inbox.iter().collect(),
            &o.paired.raw,
        ),
    ] {
        assert!(
            !frames.iter().any(|m| is_run_frame(m)),
            "{who} was sent a run frame"
        );
        o.assert_clean(who, raw);
    }
}

#[tokio::test]
async fn the_network_peer_filter_withholds_a_run_frame_even_if_one_were_broadcast() {
    // Nothing broadcasts a run frame. If something ever did, the gate every
    // network peer's frames pass through (`LocalOnly`) must still hold it back.
    let d = Daemon::start_with(
        &[Peer::Script],
        Opts {
            ws: true,
            ..Opts::default()
        },
    )
    .await;
    let mut plain = d.script().await;
    let mut tcp = d.tcp().await;
    let mut paired = connect_paired(&d).await;
    let inject = format!("INJECTED-{}", uuid::Uuid::new_v4());
    let (plain_from, tcp_from) = (plain.mark(), tcp.mark());
    let paired_from = paired.raw.len();

    let now = chrono::Utc::now();
    let output = RunOutputWire {
        head: inject.clone(),
        tail: inject.clone(),
        omitted_lines: 0,
    };
    // Every kind of run frame, each carrying the marker.
    for frame in [
        ServerMsg::RunCommandStarted {
            run_id: "injected".into(),
            client_request_id: Some("injected".into()),
            tag: TAG.into(),
            script: inject.clone(),
            cwd: inject.clone(),
            started_at: now,
            source: RunSource::Typed,
            gesture: RunGesture::Modal,
        },
        ServerMsg::RunCommandOutput {
            run_id: "injected".into(),
            text: inject.clone(),
            omitted_lines: 0,
        },
        ServerMsg::RunCommandFinished {
            run_id: "injected".into(),
            outcome: RunOutcome::Exit,
            exit_code: Some(0),
            duration_ms: 1,
            output: output.clone(),
        },
        ServerMsg::RunCommandRefused {
            client_request_id: "injected".into(),
            code: inject.clone(),
            detail: inject.clone(),
        },
        ServerMsg::RunCommandSnapshotBegin { runs: 1 },
        ServerMsg::RunCommandSnapshotRun {
            run: RunInfoWire {
                run_id: "injected".into(),
                tag: TAG.into(),
                script: inject.clone(),
                cwd: inject.clone(),
                started_at: now,
                source: RunSource::Typed,
                gesture: RunGesture::Modal,
                outcome: Some(RunOutcome::Exit),
                exit_code: Some(0),
                duration_ms: Some(1),
                output,
            },
        },
        ServerMsg::RunCommandSnapshotEnd {
            delivered: 1,
            failed: 0,
        },
        ServerMsg::RunCommandRunError {
            // The id is the one text field of this frame.
            run_id: inject.clone(),
            code: "frame_too_large".into(),
        },
    ] {
        d.server.broadcast(frame);
    }
    d.server.broadcast(ServerMsg::Pong);

    // The fence arrives behind the injected frames on every connection.
    plain
        .wait_since(plain_from, "the fence", |m| matches!(m, ServerMsg::Pong))
        .await;
    tcp.wait_since(tcp_from, "the fence", |m| matches!(m, ServerMsg::Pong))
        .await;
    paired
        .next_matching("the fence", |m| matches!(m, ServerMsg::Pong))
        .await;

    // Positive control: a local peer did get the frame, so the injection works.
    assert!(
        plain.raw[plain_from..].iter().any(|r| contains(r, &inject)),
        "the injected frame should reach a local subscriber (is the control broken?)"
    );
    assert_eq!(
        plain.raw[plain_from..]
            .iter()
            .filter(|r| contains(r, &inject))
            .count(),
        // Eight frames are injected; the snapshot's begin and end carry no text.
        6,
        "every injected frame that carries the marker reaches a local subscriber"
    );
    assert!(
        !tcp.raw[tcp_from..].iter().any(|r| contains(r, &inject)),
        "a TCP peer was sent a broadcast run frame"
    );
    assert!(
        !paired.raw[paired_from..]
            .iter()
            .any(|r| contains(r, &inject)),
        "a paired phone was sent a broadcast run frame"
    );
}

#[test]
fn every_run_frame_is_local_only_and_withheld_from_every_network_trust() {
    let now = chrono::Utc::now();
    let frames = vec![
        ServerMsg::RunCommandStarted {
            run_id: "r".into(),
            client_request_id: Some("c".into()),
            tag: "ordinary-focus".into(),
            script: "ls".into(),
            cwd: "/tmp".into(),
            started_at: now,
            source: RunSource::Typed,
            gesture: RunGesture::Modal,
        },
        ServerMsg::RunCommandOutput {
            run_id: "r".into(),
            text: "output".into(),
            omitted_lines: 0,
        },
        ServerMsg::RunCommandFinished {
            run_id: "r".into(),
            outcome: RunOutcome::Exit,
            exit_code: Some(0),
            duration_ms: 3,
            output: RunOutputWire::default(),
        },
        ServerMsg::RunCommandRefused {
            client_request_id: "c".into(),
            code: "run_command_forbidden".into(),
            detail: "no".into(),
        },
        ServerMsg::RunCommandSnapshotBegin { runs: 1 },
        ServerMsg::RunCommandSnapshotRun {
            run: RunInfoWire {
                run_id: "r".into(),
                tag: "ordinary-focus".into(),
                script: "ls".into(),
                cwd: "/tmp".into(),
                started_at: now,
                source: RunSource::Typed,
                gesture: RunGesture::Modal,
                outcome: Some(RunOutcome::Exit),
                exit_code: Some(0),
                duration_ms: Some(3),
                output: RunOutputWire {
                    head: "output".into(),
                    tail: String::new(),
                    omitted_lines: 0,
                },
            },
        },
        ServerMsg::RunCommandSnapshotEnd {
            delivered: 1,
            failed: 0,
        },
        ServerMsg::RunCommandRunError {
            run_id: "r".into(),
            code: "frame_too_large".into(),
        },
    ];
    let tags = SensitiveTags::in_memory();
    let network = [
        PeerTrust::Tcp,
        PeerTrust::Paired,
        PeerTrust::Routed,
        PeerTrust::Satellite {
            admin: SatelliteAdmin::Full,
        },
        PeerTrust::Satellite {
            admin: SatelliteAdmin::RevokeOnly,
        },
        PeerTrust::Satellite {
            admin: SatelliteAdmin::ReadOnly,
        },
        PeerTrust::Satellite {
            admin: SatelliteAdmin::Off,
        },
    ];
    for frame in &frames {
        assert_eq!(
            classify_server_msg(frame),
            ServerClass::LocalOnly,
            "{frame:?} must be classified LocalOnly"
        );
        for trust in network {
            assert!(
                !may_receive(trust, frame, &tags),
                "{trust:?} may receive {frame:?}"
            );
            assert!(
                outbound(trust, frame.clone(), &tags).is_none(),
                "{trust:?} would be sent {frame:?}"
            );
        }
    }
}

// ── the broadcast channel (guard: run frames go only to targeted channels) ───

#[tokio::test]
async fn a_broadcast_subscriber_never_sees_a_run_frame_or_its_text() {
    let o = scenario().await;
    assert!(
        !o.broadcast.is_empty(),
        "the subscriber at least saw the fence frame sent after the run"
    );
    for json in &o.broadcast {
        let v: Value = serde_json::from_str(json).unwrap();
        let t = v["type"].as_str().unwrap_or("");
        assert!(
            !t.starts_with("run_command_"),
            "a run frame on broadcast_tx: {t}"
        );
        for secret in o.secrets() {
            assert!(
                !contains(json, &secret),
                "text of the run on broadcast_tx ({secret:?}): {}",
                &json[..json.len().min(300)]
            );
        }
    }
}

// ── other local peers (guard: deliver only to run_command_ui connections) ────

#[tokio::test]
async fn a_second_operator_connection_that_did_not_declare_run_command_ui_never_sees_a_run() {
    let o = scenario().await;
    assert!(
        !o.nonui.log.iter().any(is_run_frame),
        "a verified app connection without run_command_ui was sent a run frame: {}",
        o.nonui.summary()
    );
    o.assert_clean(
        "the operator connection without run_command_ui",
        &o.nonui.raw,
    );
}

#[tokio::test]
async fn a_plain_local_peer_never_sees_a_run() {
    let o = scenario().await;
    for (who, c) in [
        ("a plain local peer", &o.plain),
        ("a local peer claiming to be the app", &o.pretender),
    ] {
        assert!(
            !c.log.iter().any(is_run_frame),
            "{who} was sent a run frame: {}",
            c.summary()
        );
        o.assert_clean(who, &c.raw);
    }
}

#[tokio::test]
async fn an_operator_connection_that_failed_its_re_check_never_sees_a_run() {
    let o = scenario().await;
    assert!(
        !o.revoked.log[o.revoked_at..].iter().any(is_run_frame),
        "a revoked operator connection was sent a run frame: {}",
        o.revoked.summary()
    );
    // Nothing of the run is anywhere in what it was sent, from the start.
    o.assert_clean("the revoked operator connection", &o.revoked.raw);
}

// ── the session in the focus ─────────────────────────────────────────────────

#[tokio::test]
async fn the_session_in_the_focus_gets_no_byte_of_a_run() {
    let o = scenario().await;
    assert_eq!(
        o.stdin_after, o.stdin_before,
        "a byte reached the session's stdin during or after the run"
    );
    let text = String::from_utf8_lossy(&o.stdin_after).into_owned();
    for secret in o.secrets() {
        assert!(!text.contains(&secret), "the session was told {secret:?}");
    }
    assert!(
        o.d.session_mgr
            .lock()
            .unwrap()
            .queued_typed_texts(TAG)
            .is_empty(),
        "something was queued for the focus"
    );
    let _ = &o.stdin_log;
}

// ── the activity store ───────────────────────────────────────────────────────

#[tokio::test]
async fn a_run_leaves_nothing_in_the_activity_store() {
    let o = scenario().await;
    let mgr = o.d.session_mgr.lock().unwrap();
    assert!(
        mgr.activity_streams_for_focus(TAG).is_empty(),
        "the focus has activity after a run"
    );
    assert!(
        !mgr.activity_health().ingesting,
        "no activity event was ingested"
    );
    drop(mgr);
    assert_eq!(o.d.terminal_count(), 0, "a run is no terminal either");
}

// ── the log (guard: the runner never logs what a command printed) ────────────

#[tokio::test]
async fn run_output_is_never_in_a_log_line() {
    let o = scenario().await;
    // The capture works from a std thread at debug level (where a careless
    // `debug!` of the output in the runner would be).
    let probe = format!("LOGPROBE-{}", uuid::Uuid::new_v4());
    let p = probe.clone();
    std::thread::spawn(move || tracing::debug!("{p}"))
        .join()
        .unwrap();
    let logs = ws::captured_logs();
    assert!(
        logs.contains(&probe),
        "the TRACE capture did not record a debug line from a std thread"
    );
    for secret in o.secrets() {
        assert!(
            !logs.contains(&secret),
            "a log line holds {secret:?}:\n{}",
            logs.lines()
                .filter(|l| l.contains(&secret))
                .take(5)
                .collect::<Vec<_>>()
                .join("\n")
        );
    }
}

// ── the audit file ───────────────────────────────────────────────────────────

#[tokio::test]
async fn the_audit_file_holds_a_digest_and_counts_never_the_script_the_directory_or_the_output() {
    let o = scenario().await;
    let finished =
        o.d.wait_audit("run_finished", 1, |l| l["event"] == "run_finished")
            .await;
    let audit = o.d.audit();
    let started = audit
        .iter()
        .find(|l| l["event"] == "run_started")
        .expect("run_started");
    assert_eq!(started["run_id"], o.run_id.as_str());
    assert_eq!(started["tag"], TAG);
    assert_eq!(started["sha256"], sha256_hex(&o.script).as_str());
    assert_eq!(started["bytes"], o.script.len());
    assert_eq!(started["lines"], o.script.lines().count());
    let hex = started["sha256"].as_str().unwrap();
    assert!(
        hex.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f')),
        "lowercase hex"
    );
    assert_eq!(finished[0]["run_id"], o.run_id.as_str());
    assert_eq!(finished[0]["outcome"], "exit");
    assert_eq!(finished[0]["output_lines"], 2);
    assert_eq!(finished[0]["output_bytes"], 2 * (o.canary.len() + 1));
    let text = o.d.audit_text();
    for secret in o.secrets() {
        assert!(
            !text.contains(&secret),
            "the audit file holds {secret:?}:\n{text}"
        );
    }
    assert!(!text.contains("RUNCANARY"));
    assert!(
        !text.contains("printf"),
        "the script is not in the audit file"
    );
}

// ── a later connection ───────────────────────────────────────────────────────

#[tokio::test]
async fn a_finished_run_reaches_a_later_connection_only_through_its_own_snapshot_and_only_with_run_command_ui(
) {
    // Connect order: the starter, then a late app without the capability, a
    // plain process, and finally a late app that declares it.
    let d = Daemon::start_with(
        &[Peer::App, Peer::App, Peer::Script, Peer::App],
        Opts {
            ws: true,
            ..Opts::default()
        },
    )
    .await;
    let mut starter = d.app().await;
    let canary = format!("RUNCANARY-{}", uuid::Uuid::new_v4());
    let (first, second) = canary.split_at(6);
    let script = format!("A='{first}'\nB='{second}'\nprintf '%s%s\\n' \"$A\" \"$B\"\nprintf '%s%s\\n' \"$A\" \"$B\" >&2");
    let (run_id, fin) = starter.run(&script, Some(&d.work)).await;
    assert_eq!(fin.outcome, RunOutcome::Exit);

    let mut nonui = d.app_without_run_ui().await;
    let mut plain = d.script().await;
    let mut tcp = d.tcp().await;
    let mut paired = connect_paired(&d).await;
    let mut late = d.app().await;
    for c in [&mut nonui, &mut plain] {
        c.sync().await;
        c.settle_ms(150).await;
    }
    tcp.sync().await;
    paired.sync().await;

    // The late app that declares run_command_ui is sent it, once, as a snapshot.
    let runs = late.snapshot_since(0).await;
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].run_id, run_id);
    assert_eq!(runs[0].outcome, Some(RunOutcome::Exit));
    assert_eq!(
        format!("{}{}", runs[0].output.head, runs[0].output.tail),
        format!("{canary}\n{canary}\n")
    );
    assert_eq!(
        late.log.iter().filter(|m| is_run_frame(m)).count(),
        3,
        "only the snapshot (begin, one run, end): {}",
        late.summary()
    );

    // No one else is, and the canary is on no other connection.
    for (who, frames, raw) in [
        (
            "the late operator connection without run_command_ui",
            nonui.log.iter().collect::<Vec<_>>(),
            &nonui.raw,
        ),
        (
            "the plain local peer",
            plain.log.iter().collect(),
            &plain.raw,
        ),
        ("the TCP peer", tcp.log.iter().collect(), &tcp.raw),
        (
            "the paired phone",
            paired.inbox.iter().collect(),
            &paired.raw,
        ),
    ] {
        assert!(
            !frames.iter().any(|m| is_run_frame(m)),
            "{who} was sent a run frame"
        );
        for frame in raw {
            assert!(!contains(frame, &canary), "{who} was sent the canary");
        }
    }
}

// ── starting is for the app alone: a paired phone ────────────────────────────

#[tokio::test]
async fn a_paired_phone_cannot_start_a_run() {
    let d = Daemon::start_with(
        &[],
        Opts {
            ws: true,
            ..Opts::default()
        },
    )
    .await;
    let mut phone = connect_paired(&d).await;
    phone
        .send(&ClientMsg::RunCommandStart {
            client_request_id: "phone-1".into(),
            tag: TAG.into(),
            script: "echo PHONECMDMARK".into(),
            cwd: Some(d.work.display().to_string()),
            gesture: RunGesture::Modal,
            source: Default::default(),
        })
        .await;
    let reply = phone
        .next_matching("a refusal", |m| matches!(m, ServerMsg::Error { .. }))
        .await;
    assert!(
        matches!(&reply, ServerMsg::Error { message } if message.starts_with("requires_secure_connection")),
        "got {reply:?}"
    );
    let is_run_frame_json = |raw: &String| {
        serde_json::from_str::<Value>(raw)
            .ok()
            .and_then(|v| v["type"].as_str().map(|t| t.starts_with("run_command_")))
            .unwrap_or(false)
    };
    assert!(
        !phone.raw.iter().any(is_run_frame_json),
        "a run frame reached the phone"
    );
    assert_eq!(d.invocation_count(), 0);
    let lines = d
        .wait_audit("a run_refused line", 1, |l| l["event"] == "run_refused")
        .await;
    assert_eq!(lines[0]["code"], "requires_secure_connection");
    assert!(!d.audit_text().contains("PHONECMDMARK"));
}
