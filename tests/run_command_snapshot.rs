//! Run Command: the reconnect snapshot, and the size of every run frame.
//!
//! A connection that declares `run_command_ui` is sent what the daemon holds
//! as `RunCommandSnapshotBegin {runs: N}`, then exactly N frames (each one run
//! whole as a `RunCommandSnapshotRun`, or a small `RunCommandRunError` naming a
//! run that would not fit), then `RunCommandSnapshotEnd {delivered, failed}`.
//! No frame of it can come near the connection's frame limit
//! (`MAX_FRAME_LEN`, which silently drops a bigger one), whatever the
//! commands printed and however they were written: that is what these cover,
//! over a real socket, with the worst inputs the limits allow.

use nostromo::ipc::protocol::{
    RunGesture, RunInfoWire, RunOutcome, RunOutputWire, RunSource, ServerMsg, MAX_FRAME_LEN,
};
use nostromo::terminal::run::{json_len, RunLimits};
use rand::rngs::StdRng;
use rand::seq::SliceRandom;
use rand::{Rng, SeedableRng};

#[path = "support/run_rig.rs"]
mod rig;
use rig::*;

/// 5,000 lines of 100 characters: about 500 KB, so far more than a run keeps
/// (256 KiB), and 16 of them are more than one frame may hold.
const HUNDRED_CHAR_LINES: &str = "awk 'BEGIN { s = sprintf(\"%100s\", \"\"); gsub(/ /, \"x\", s); for (i = 0; i < 5000; i++) print s }'";

/// What a frame costs on the wire (the daemon's own JSON).
fn assert_all_under_the_frame_limit(who: &str, raw: &[String]) {
    for (i, frame) in raw.iter().enumerate() {
        assert!(
            frame.len() < MAX_FRAME_LEN,
            "{who}: frame {i} is {} bytes, over the {MAX_FRAME_LEN} limit",
            frame.len()
        );
    }
}

// ── the snapshot of many large runs ──────────────────────────────────────────

#[tokio::test]
async fn sixteen_finished_runs_of_five_thousand_hundred_character_lines_all_reconnect_under_the_frame_limit(
) {
    // Realistic limits: only the timeouts are short.
    let d = Daemon::start(&[Peer::App, Peer::App]).await;
    let mut starter = d.app().await;
    let mut ids = Vec::new();
    for _ in 0..16 {
        let (id, fin) = starter.run(HUNDRED_CHAR_LINES, Some(&d.work)).await;
        assert_eq!(fin.outcome, RunOutcome::Exit);
        ids.push(id);
    }

    // The app reconnects.
    let mut late = d.app().await;
    let snap = late.snapshot_whole_since(0).await;
    assert_eq!(snap.promised, 16);
    assert_eq!(snap.runs.len(), 16);
    assert!(
        snap.failed.is_empty(),
        "no run may be missing: {:?}",
        snap.failed
    );
    let got: Vec<&str> = snap.runs.iter().map(|r| r.run_id.as_str()).collect();
    assert_eq!(got, ids.iter().map(String::as_str).collect::<Vec<_>>());
    assert!(matches!(
        &late.log[snap.end_at],
        ServerMsg::RunCommandSnapshotEnd {
            delivered: 16,
            failed: 0
        }
    ));

    for run in &snap.runs {
        assert_eq!(run.outcome, Some(RunOutcome::Exit));
        let kept = run.output.head.lines().count() + run.output.tail.lines().count();
        assert_eq!(
            kept as u64 + run.output.omitted_lines,
            5_000,
            "every line is kept or counted"
        );
        assert!(
            run.output.omitted_lines > 0,
            "it printed more than it keeps"
        );
    }
    // Every frame of the snapshot, and everything else either connection got,
    // fits one frame.
    for frame in &late.log {
        if let Ok(bytes) = serde_json::to_vec(frame) {
            assert!(bytes.len() < MAX_FRAME_LEN, "{} bytes", bytes.len());
        }
    }
    assert_all_under_the_frame_limit("the reconnecting app", &late.raw);
    assert_all_under_the_frame_limit("the app that ran them", &starter.raw);
}

/// A script of about 64 KiB whose every character takes six bytes encoded
/// (control characters other than the ones JSON gives a short escape, and not
/// NUL, which an argument cannot hold), inside a comment the shell accepts;
/// then a command printing about 256 KiB of the characters that take two
/// (tab, newline, quote, backslash): the two worst inputs the limits allow.
fn worst_case_script() -> String {
    let six_byte_controls: Vec<char> = (0x01u8..=0x1f)
        .filter(|b| !matches!(b, 0x08 | 0x09 | 0x0a | 0x0c | 0x0d))
        .map(char::from)
        .collect();
    let printer = r#"awk 'BEGIN { t = ""; for (i = 0; i < 126; i++) t = t "\t"; for (n = 0; n < 4000; n++) print t "\\\"" }'"#;
    let (head, tail) = (": '", format!("'\n{printer}"));
    let body_len = 64 * 1024 - head.len() - tail.len() - 16;
    let body: String = six_byte_controls.iter().cycle().take(body_len).collect();
    let script = format!("{head}{body}{tail}");
    assert!(
        script.len() <= 64 * 1024,
        "the script must be one the daemon accepts"
    );
    script
}

#[tokio::test]
async fn twenty_worst_case_runs_in_one_focus_all_reconnect_under_the_frame_limit() {
    let d = Daemon::start(&[Peer::App, Peer::App]).await;
    let mut starter = d.app().await;
    let script = worst_case_script();
    let mut ids = Vec::new();
    for _ in 0..20 {
        let (id, fin) = starter.run(&script, Some(&d.work)).await;
        assert_eq!(
            fin.outcome,
            RunOutcome::Exit,
            "the worst-case script must run"
        );
        ids.push(id);
    }

    let mut late = d.app().await;
    let snap = late.snapshot_whole_since(0).await;
    assert_eq!(snap.promised, 20);
    assert_eq!(snap.runs.len(), 20);
    assert!(snap.failed.is_empty(), "{:?}", snap.failed);
    for (run, id) in snap.runs.iter().zip(&ids) {
        assert_eq!(&run.run_id, id);
        assert_eq!(run.script, script, "the script came back whole");
        assert!(run.output.omitted_lines > 0);
    }
    assert_all_under_the_frame_limit("the reconnecting app", &late.raw);
    assert_all_under_the_frame_limit("the app that ran them", &starter.raw);
    let biggest = late.raw[snap.begin_at..snap.end_at]
        .iter()
        .map(String::len)
        .max()
        .unwrap();
    assert!(
        biggest > 700_000,
        "the test is no longer the worst case: the biggest frame is {biggest} bytes"
    );
    // The live frames of the starter were as large and none was replaced.
    assert!(
        !starter
            .log
            .iter()
            .any(|m| matches!(m, ServerMsg::RunCommandRunError { .. })),
        "a run frame did not fit: {}",
        starter.summary()
    );
}

// ── order, Stop, emptiness, live frames ──────────────────────────────────────

#[tokio::test]
async fn a_connection_attaching_while_a_run_is_running_gets_it_first_and_can_stop_it() {
    let d = Daemon::start(&[Peer::App, Peer::App]).await;
    let mut first = d.app().await;
    let (finished_id, _) = first.run("echo finished-first", Some(&d.work)).await;
    let req = first
        .start(TAG, "echo early\nsleep 600", Some(&d.work))
        .await;
    let running_id = first.started(&req).await;
    first
        .wait_since(0, "the run's first output", |m| {
            matches!(m, ServerMsg::RunCommandOutput { run_id, text, .. } if *run_id == running_id && text.contains("early"))
        })
        .await;

    let mut second = d.app().await;
    let snap = second.snapshot_whole_since(0).await;
    assert_eq!(snap.promised, 2);
    assert_eq!(
        snap.runs
            .iter()
            .map(|r| r.run_id.as_str())
            .collect::<Vec<_>>(),
        [running_id.as_str(), finished_id.as_str()],
        "the running run is first though it started after the finished one"
    );
    assert!(snap.runs[0].outcome.is_none());

    // Stop works from the connection that attached while it ran.
    second.stop(&running_id).await;
    let fin = second.finished(&running_id).await;
    assert_eq!(fin.outcome, RunOutcome::Stopped);
    assert_eq!(
        first.finished(&running_id).await.outcome,
        RunOutcome::Stopped
    );
    // Nothing live came before the snapshot's end.
    for (i, m) in second.log.iter().enumerate() {
        if matches!(
            m,
            ServerMsg::RunCommandOutput { .. } | ServerMsg::RunCommandFinished { .. }
        ) {
            assert!(
                i > snap.end_at,
                "a live frame at {i} before the end at {}",
                snap.end_at
            );
        }
    }
}

#[tokio::test]
async fn a_daemon_with_no_runs_sends_begin_zero_then_end_zero() {
    let d = Daemon::start(&[Peer::App]).await;
    let mut app = d.app().await;
    let snap = app.snapshot_whole_since(0).await;
    assert_eq!(snap.promised, 0);
    assert!(snap.runs.is_empty() && snap.failed.is_empty());
    assert_eq!(
        snap.end_at,
        snap.begin_at + 1,
        "End follows Begin at once: {}",
        app.summary()
    );
    assert!(matches!(
        &app.log[snap.end_at],
        ServerMsg::RunCommandSnapshotEnd {
            delivered: 0,
            failed: 0
        }
    ));
}

#[tokio::test]
async fn a_run_too_big_for_the_frame_budget_is_named_in_the_snapshot_and_the_others_are_delivered()
{
    let d = Daemon::start_with(
        &[Peer::App, Peer::App],
        Opts {
            limits: RunLimits {
                frame_budget: 12_000,
                ..quick_limits()
            },
            ..Opts::default()
        },
    )
    .await;
    let mut starter = d.app().await;
    let req = starter
        .start(
            TAG,
            "awk 'BEGIN { for (i = 0; i < 400; i++) print \"0123456789012345678901234567890123456789\" }'",
            Some(&d.work),
        )
        .await;
    let big = starter.started(&req).await;
    let (small, _) = starter.run("echo hi", Some(&d.work)).await;
    // The big run's finished frame did not fit: an error names it instead.
    starter
        .wait_since(0, "an error naming the big run", |m| {
            matches!(m, ServerMsg::RunCommandRunError { run_id, code } if *run_id == big && code == "frame_too_large")
        })
        .await;
    eventually("the big run to be recorded", || {
        d.terminals
            .lock()
            .unwrap()
            .runs()
            .snapshot()
            .iter()
            .any(|r| r.run_id == big && r.outcome.is_some())
    })
    .await;

    let mut late = d.app().await;
    let snap = late.snapshot_whole_since(0).await;
    assert_eq!(snap.promised, 2);
    assert_eq!(snap.failed, [big]);
    assert_eq!(
        snap.runs
            .iter()
            .map(|r| r.run_id.clone())
            .collect::<Vec<_>>(),
        [small]
    );
    assert!(matches!(
        &late.log[snap.end_at],
        ServerMsg::RunCommandSnapshotEnd {
            delivered: 1,
            failed: 1
        }
    ));
    for (frame, raw) in late.log.iter().zip(&late.raw) {
        if is_run_frame(frame) {
            assert!(
                raw.len() <= 12_000,
                "a {} byte run frame went out",
                raw.len()
            );
        }
    }
}

// ── the arithmetic behind the budget ─────────────────────────────────────────

fn alphabets() -> Vec<(&'static str, Vec<char>)> {
    let controls: Vec<char> = (0u8..=0x1f).map(char::from).chain(['\u{7f}']).collect();
    let escapes = vec!['"', '\\', '\n', '\r', '\t', '\u{8}', '\u{c}'];
    let multibyte = vec![
        'é',
        '€',
        '😀',
        '日',
        '\u{2028}',
        '\u{2029}',
        '\u{FFFD}',
        '\u{10FFFF}',
        '\u{80}',
        '\u{9f}',
    ];
    let mut mixed: Vec<char> = controls
        .iter()
        .chain(&escapes)
        .chain(&multibyte)
        .copied()
        .collect();
    mixed.extend(' '..='~');
    vec![
        ("control bytes", controls),
        ("quotes, backslashes and short escapes", escapes),
        ("multibyte", multibyte),
        ("mixed", mixed),
    ]
}

fn random_text(rng: &mut StdRng, alphabet: &[char], len: usize) -> String {
    (0..len)
        .map(|_| *alphabet.choose(rng).expect("a non-empty alphabet"))
        .collect()
}

/// What `serde_json` writes for the content of the string `s` (between its quotes).
fn encoded_len(s: &str) -> usize {
    serde_json::to_string(s).unwrap().len() - 2
}

#[test]
fn json_len_is_exactly_the_encoded_size_of_any_string() {
    // Every character in the ranges that matter, alone.
    for cp in (0u32..=0x2fff).chain(0xFFF0..=0x10005) {
        if let Some(c) = char::from_u32(cp) {
            let s = c.to_string();
            assert_eq!(json_len(&s), encoded_len(&s), "U+{cp:04X}");
        }
    }
    // Random strings from the worst alphabets.
    let mut rng = StdRng::seed_from_u64(0x1e55_1e55);
    for (name, alphabet) in alphabets() {
        for _ in 0..1_000 {
            let len = rng.gen_range(0..400);
            let s = random_text(&mut rng, &alphabet, len);
            assert_eq!(json_len(&s), encoded_len(&s), "{name}: {s:?}");
        }
    }
    assert_eq!(json_len(""), 0);
}

#[test]
fn a_run_frame_never_encodes_larger_than_its_texts_plus_the_four_kib_allowance_nor_over_the_default_budget(
) {
    let budget = RunLimits::default().frame_budget;
    let allowance = 4 * 1024;
    let mut rng = StdRng::seed_from_u64(0xf4a3_e512);
    let now = chrono::Utc::now();
    let alphabets = alphabets();
    for round in 0..24 {
        // The largest text every field may hold, in the worst alphabet; the
        // first rounds are the plain worst case, the rest are random sizes.
        let sized = |rng: &mut StdRng, max: usize| {
            if round < 4 {
                max
            } else {
                rng.gen_range(0..=max)
            }
        };
        let text = |rng: &mut StdRng, max: usize| {
            let (_, alphabet) = &alphabets[rng.gen_range(0..alphabets.len())];
            let len = sized(rng, max);
            random_text(rng, alphabet, len)
        };
        let script = text(&mut rng, 64 * 1024);
        let cwd = text(&mut rng, 4_096);
        let tag = text(&mut rng, 128);
        let head = text(&mut rng, 128 * 1024);
        let tail = text(&mut rng, 128 * 1024);
        let live = text(&mut rng, 64 * 1024);
        let run_id = uuid::Uuid::new_v4().to_string();
        let output = RunOutputWire {
            head: head.clone(),
            tail: tail.clone(),
            omitted_lines: u64::MAX,
        };
        let info = RunInfoWire {
            run_id: run_id.clone(),
            tag: tag.clone(),
            script: script.clone(),
            cwd: cwd.clone(),
            started_at: now,
            source: RunSource::Typed,
            gesture: RunGesture::ShiftReview,
            outcome: Some(RunOutcome::TimedOut),
            exit_code: Some(i32::MIN),
            duration_ms: Some(u64::MAX),
            output: output.clone(),
        };
        let frames: Vec<(&str, ServerMsg, usize)> = vec![
            (
                "started",
                ServerMsg::RunCommandStarted {
                    run_id: run_id.clone(),
                    client_request_id: Some("x".repeat(64)),
                    tag: tag.clone(),
                    script: script.clone(),
                    cwd: cwd.clone(),
                    started_at: now,
                    source: RunSource::Typed,
                    gesture: RunGesture::ShiftReview,
                },
                json_len(&tag) + json_len(&script) + json_len(&cwd),
            ),
            (
                "output",
                ServerMsg::RunCommandOutput {
                    run_id: run_id.clone(),
                    text: live.clone(),
                    omitted_lines: u64::MAX,
                },
                json_len(&live),
            ),
            (
                "finished",
                ServerMsg::RunCommandFinished {
                    run_id: run_id.clone(),
                    outcome: RunOutcome::TimedOut,
                    exit_code: Some(i32::MIN),
                    duration_ms: u64::MAX,
                    output,
                },
                json_len(&head) + json_len(&tail),
            ),
            (
                "snapshot run",
                ServerMsg::RunCommandSnapshotRun { run: info },
                json_len(&tag)
                    + json_len(&script)
                    + json_len(&cwd)
                    + json_len(&head)
                    + json_len(&tail),
            ),
        ];
        for (name, frame, texts) in frames {
            let encoded = serde_json::to_vec(&frame).unwrap().len();
            assert!(
                encoded <= texts + allowance,
                "round {round}, {name}: {encoded} bytes encoded, its texts take {texts}"
            );
            assert!(
                encoded < budget,
                "round {round}, {name}: {encoded} bytes is over the default budget {budget}"
            );
        }
    }
    assert!(
        budget < MAX_FRAME_LEN,
        "the budget is under the frame limit"
    );
}
