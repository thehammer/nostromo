//! Run Command: a command's output is text, and nothing else, by the time it
//! leaves the daemon.
//!
//! What a command prints is untrusted: terminal escapes (colours, cursor
//! moves, an OSC 8 hyperlink, an OSC 52 clipboard write), control characters,
//! Unicode that reorders or hides text. The daemon cleans it once, so every
//! frame (started, output, finished, snapshot), every record and the audit
//! file hold plain text, counted and capped as plain text. These run real
//! commands that print the worst of it and read every byte that came out.

use nostromo::ipc::protocol::{RunOutcome, ServerMsg};

#[path = "support/run_rig.rs"]
mod rig;
use rig::*;

/// The end of a line that was cut (a line cap of 32 KiB holds it).
const LINE_CUT: &str = "… [line cut]";
const LINE_CAP: usize = 32 * 1024;

/// Prints, in order: a colour, a screen clear and cursor home, an OSC 8
/// hyperlink, an OSC 52 clipboard write, a right-to-left override, a NUL and a
/// BEL, and a progress bar's carriage returns. The words that must not come
/// out (`evil.example`, `ZXZpbA`) are assembled by the shell, so they are not
/// in the script text either.
const NASTY: &str = r#"H1=evil.exa; H2=mple; B1=ZXZp; B2=bA==
printf '\033[31mred\033[0m\n'
printf '\033[2J\033[Hcleared\n'
printf '\033]8;;http://%s%s\033\\link\033]8;;\033\\\n' "$H1" "$H2"
printf '\033]52;c;%s%s\007clip\n' "$B1" "$B2"
printf '\342\200\256rtl\n'
printf 'a\000b\007c\n'
printf '10%%\r50%%\r100%%\n'"#;

/// What that prints, as plain text.
const NASTY_CLEAN: &str = "red\ncleared\nlink\nclip\n\u{FFFD}rtl\nabc\n10%\n50%\n100%\n";

/// Nothing of these may be in any frame or the audit file: the controls as the
/// daemon would escape them in JSON (and raw), the override, and the words
/// that only the escape sequences carried.
fn forbidden() -> Vec<(&'static str, String)> {
    vec![
        ("ESC", "\\u001b".into()),
        ("BEL", "\\u0007".into()),
        ("NUL", "\\u0000".into()),
        ("a raw ESC", "\u{1b}".into()),
        ("a raw BEL", "\u{7}".into()),
        ("a raw NUL", "\u{0}".into()),
        ("U+202E", "\u{202e}".into()),
        ("U+202E escaped", "\\u202e".into()),
        ("the hyperlink target", "evil.example".into()),
        ("the clipboard payload", "ZXZpbA".into()),
    ]
}

fn assert_none_of_it(who: &str, texts: &[String]) {
    for (what, needle) in forbidden() {
        for t in texts {
            assert!(
                !contains(t, &needle),
                "{who}: {what} is in {}",
                &t[..t.len().min(300)]
            );
        }
    }
}

#[tokio::test]
async fn escapes_controls_and_invisible_characters_never_leave_the_daemon_and_the_text_survives() {
    let d = Daemon::start(&[Peer::App, Peer::App]).await;
    let mut starter = d.app().await;
    let (id, fin) = starter.run(NASTY, Some(&d.work)).await;
    assert_eq!(fin.outcome, RunOutcome::Exit);

    // The finished frame is the clean text: the visible words stay.
    assert_eq!(fin.output.head, NASTY_CLEAN);
    assert!(fin.output.head.contains("red") && fin.output.head.contains("link"));
    assert!(fin.output.tail.is_empty());
    // What was sent live was a start of the same text.
    starter.sync().await;
    assert!(NASTY_CLEAN.starts_with(&starter.live_text(&id)));

    // A reconnecting connection's snapshot is clean too.
    let mut late = d.app().await;
    let snap = late.snapshot_whole_since(0).await;
    assert_eq!(snap.runs.len(), 1);
    assert_eq!(snap.runs[0].output.head, NASTY_CLEAN);

    // No frame of any kind, to either connection, carries any of it.
    assert_none_of_it("the connection that ran it", &starter.raw);
    assert_none_of_it("the reconnecting connection", &late.raw);
    // The script is in the Started frame and the snapshot, as typed: it holds
    // the backslash escapes and the pieces, never the bytes.
    assert!(starter.log.iter().any(|m| matches!(
        m,
        ServerMsg::RunCommandStarted { script, .. } if script == NASTY
    )));

    // The audit counts the clean text, and holds none of it.
    let finished = d
        .wait_audit("run_finished", 1, |l| l["event"] == "run_finished")
        .await;
    assert_eq!(finished[0]["output_bytes"], NASTY_CLEAN.len());
    assert_eq!(finished[0]["output_lines"], 9);
    assert_none_of_it("the audit file", &[d.audit_text()]);
}

#[tokio::test]
async fn a_line_over_thirty_two_kib_ends_in_the_marker_live_and_in_the_head_and_the_next_line_is_whole(
) {
    let d = Daemon::start(&[Peer::App]).await;
    let mut app = d.app().await;
    // The pause lets the live view be flushed before the run ends.
    let (id, fin) = app
        .run(
            "awk 'BEGIN { for (i = 0; i < 50000; i++) printf \"x\"; print \"\"; print \"after\" }'; sleep 1",
            Some(&d.work),
        )
        .await;
    assert_eq!(fin.outcome, RunOutcome::Exit);
    let expected = format!(
        "{}{LINE_CUT}\nafter\n",
        "x".repeat(LINE_CAP - LINE_CUT.len())
    );
    assert_eq!(fin.output.head, expected, "the finished head");
    assert!(fin.output.tail.is_empty());
    app.sync().await;
    assert_eq!(app.live_text(&id), expected, "the live text");
    let finished = d
        .wait_audit("run_finished", 1, |l| l["event"] == "run_finished")
        .await;
    assert_eq!(
        finished[0]["output_bytes"],
        expected.len(),
        "the audit counts what was kept, not the 50,000 bytes printed"
    );
    assert_eq!(finished[0]["output_lines"], 2);
}

#[tokio::test]
async fn a_cut_line_in_the_tail_ends_in_the_marker_and_the_counts_are_of_the_clean_text() {
    let d = Daemon::start(&[Peer::App]).await;
    let mut app = d.app().await;
    let (_, fin) = app
        .run(
            "awk 'BEGIN { for (i = 0; i < 3000; i++) print \"filler \" i; for (i = 0; i < 50000; i++) printf \"y\"; print \"\"; print \"end\" }'",
            Some(&d.work),
        )
        .await;
    assert_eq!(fin.outcome, RunOutcome::Exit);
    let cut_line = format!("{}{LINE_CUT}\n", "y".repeat(LINE_CAP - LINE_CUT.len()));
    assert!(
        fin.output.tail.ends_with(&format!("{cut_line}end\n")),
        "the tail ends with the cut line and the one after it"
    );
    assert!(
        fin.output.omitted_lines > 0,
        "the filler overflowed the head"
    );
    let expected_bytes: usize = (0..3000)
        .map(|i| format!("filler {i}\n").len())
        .sum::<usize>()
        + cut_line.len()
        + "end\n".len();
    let finished = d
        .wait_audit("run_finished", 1, |l| l["event"] == "run_finished")
        .await;
    assert_eq!(finished[0]["output_bytes"], expected_bytes);
    assert_eq!(finished[0]["output_lines"], 3002);
}
