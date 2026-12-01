//! A message an Act device sends to a session (`send_device_message`), and a
//! Stop an Act device sends (`interrupt_from_device`), through a real
//! `SessionManager` and stub `sh` children (see `turn_note_tests`).
//!
//! Contract under test (Act slice 2):
//!
//! * a device message to an idle session is written at once (`Delivered`); to
//!   a session in a turn it is queued (`Queued`), shown in the queue view as
//!   the device's and takeable-back, and written after the turn;
//! * every message ends one way, and its sender hears which: taken back or
//!   removed at the Mac (`TakenBack`), dropped by a Stop (`StoppedOnHost`),
//!   lost with the session (`SessionEnded`), or written (`Delivered`); a
//!   typed neighbour dropped by the same Stop comes back to the Mac, the
//!   device's message does not;
//! * a device message never merges with its neighbours;
//! * the turn a device's message starts is labelled with the device, from the
//!   daemon's own record and never from what the text says, and the label
//!   survives a rebuild of the transcript (through the notes ledger) without
//!   becoming a visible block;
//! * a device's Stop names the turn it means: another turn than the running
//!   one is `NotRunning` and writes nothing; one that stops a turn leaves
//!   "Stopped from <device>" after it.

use std::collections::VecDeque;

use super::merge;
use super::queue::EntryKind;
use super::turn_note_tests::{
    contents, eventually, frames_read, session, spawn_stub, turn_runs, wait_for_contents, Offer,
    Reap,
};
use super::*;
use crate::ipc::devices::DeviceKind;
use crate::ipc::protocol::{QueueEntryKindWire, QueueResultCode};
use crate::ipc::stream_json::{SentFrom, SessionTranscript, Turn, TurnBlock};
use crate::model::notes::{self, LedgerNote, NoteKind};

const PHONE: &str = "Hammer's iPhone";

const ASSISTANT_LINE: &str = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"ok"}]}}"#;
const RESULT_LINE: &str = r#"{"type":"result","subtype":"success","is_error":false,"duration_ms":1,"total_cost_usd":0.0}"#;

// ── rig ───────────────────────────────────────────────────────────────────────

fn sender(name: &str) -> DeviceSender {
    DeviceSender {
        device_id: "dev-1".into(),
        device_name: name.into(),
        device_kind: DeviceKind::Iphone,
        action_id: Uuid::new_v4().to_string(),
    }
}

type Heard = Arc<Mutex<Vec<DeviceOutcome>>>;

/// A hook that remembers every outcome it hears.
fn recorder() -> (OutcomeHook, Heard) {
    let heard: Heard = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&heard);
    (
        OutcomeHook::new(move |o| sink.lock().unwrap().push(o)),
        heard,
    )
}

fn heard(h: &Heard) -> Vec<DeviceOutcome> {
    h.lock().unwrap().clone()
}

/// A stub session whose turn is running (no message of ours started it), so
/// every send queues. It records what it reads on stdin.
fn busy_session(dir: &tempfile::TempDir) -> (Reap, Shared, PathBuf) {
    let (reap, shared, out) = session(dir, "t", &Arc::new(Offer::default()));
    *lock_recover(&shared.state) = SessionState::MidTurn;
    (reap, shared, out)
}

/// A stub session that echoes every user frame back as the CLI does
/// (`isReplay`) and answers it. With `complete` it ends the turn; without,
/// the turn stays open. It records every frame it reads in `stdin.log`.
fn echo_session(dir: &tempfile::TempDir, complete: bool) -> (Reap, Shared, PathBuf) {
    let out = dir.path().join("stdin.log");
    let result = if complete {
        format!("printf '%s\\n' '{RESULT_LINE}'")
    } else {
        ":".to_string()
    };
    let script = format!(
        r#"while IFS= read -r line; do
  printf '%s\n' "$line" >> '{out}'
  case "$line" in
    *'"type":"user"'*)
      printf '%s\n' "${{line%\}}}},\"isReplay\":true}}"
      printf '%s\n' '{ASSISTANT_LINE}'
      {result}
      ;;
  esac
done"#,
        out = out.display(),
    );
    let mut mgr = SessionManager::with_store_path(dir.path().join("sessions.json"));
    spawn_stub(&mut mgr, "t", &script);
    let shared = mgr.sessions["t"].shared.clone();
    (Reap(mgr), shared, out)
}

fn turns_of(shared: &Shared) -> Vec<Turn> {
    lock_recover(&shared.transcript).snapshot()
}

/// Wait until the session has `n` turns, all finished.
async fn wait_complete(shared: &Shared, n: usize) -> Vec<Turn> {
    eventually(&format!("{n} finished turns"), || {
        let turns = turns_of(shared);
        (turns.len() >= n && turns.iter().all(|t| t.is_complete)).then_some(turns)
    })
    .await
}

fn ledger_of(shared: &Shared) -> Vec<LedgerNote> {
    notes::load(&shared.ctx.hub.paths.notes_dir, &shared.ctx.session_id)
}

fn phone_label() -> Option<SentFrom> {
    Some(SentFrom {
        device_name: PHONE.into(),
        device_kind: DeviceKind::Iphone,
    })
}

fn interrupt_frames(out: &Path) -> usize {
    frames_read(out)
        .iter()
        .filter(|f| f["type"] == "control_request")
        .count()
}

fn user_frames(out: &Path) -> Vec<String> {
    frames_read(out)
        .iter()
        .filter(|f| f["type"] == "user")
        .filter_map(|f| f["message"]["content"].as_str().map(str::to_owned))
        .collect()
}

fn device_entry(text: &str) -> PendingMessage {
    let mut m = PendingMessage::user(text, &[]);
    m.kind = EntryKind::Device {
        device_id: "dev-1".into(),
        device_name: PHONE.into(),
        device_kind: DeviceKind::Iphone,
        action_id: "action-1".into(),
    };
    m
}

fn typed(text: &str) -> PendingMessage {
    PendingMessage::typed(text, &[], None)
}

// ── written at once, or queued ───────────────────────────────────────────────

#[tokio::test]
async fn a_device_message_to_an_idle_session_is_written_at_once_and_delivered() {
    let dir = tempfile::tempdir().unwrap();
    let (mut reap, _shared, out) = session(&dir, "t", &Arc::new(Offer::default()));
    let (hook, heard_by) = recorder();

    reap.0
        .send_device_message("t", "hello from the phone", sender(PHONE), hook)
        .unwrap();

    assert_eq!(wait_for_contents(&out, 1).await, ["hello from the phone"]);
    assert_eq!(heard(&heard_by), [DeviceOutcome::Delivered]);
}

#[tokio::test]
async fn a_device_message_to_a_session_in_a_turn_is_queued_shown_as_the_devices_and_written_after_the_turn(
) {
    let dir = tempfile::tempdir().unwrap();
    let (mut reap, shared, out) = busy_session(&dir);
    let (hook, heard_by) = recorder();

    let id = reap
        .0
        .send_device_message("t", "when you are done", sender(PHONE), hook)
        .unwrap();

    assert_eq!(heard(&heard_by), [DeviceOutcome::Queued]);
    let snap = shared.queue_view().current();
    assert_eq!(snap.entries.len(), 1);
    let entry = &snap.entries[0];
    assert_eq!(entry.id, id);
    assert_eq!(entry.kind, QueueEntryKindWire::Device);
    assert_eq!(entry.device_name.as_deref(), Some(PHONE));
    assert_eq!(entry.text, "when you are done");
    assert!(entry.can_take_back);
    assert!(contents(&out).is_empty(), "not written while the turn runs");

    advance(&shared);

    assert_eq!(wait_for_contents(&out, 1).await, ["when you are done"]);
    assert_eq!(
        heard(&heard_by),
        [DeviceOutcome::Queued, DeviceOutcome::Delivered]
    );
}

#[tokio::test]
async fn a_typed_entry_is_not_shown_as_a_device_entry() {
    let dir = tempfile::tempdir().unwrap();
    let (mut reap, shared, _out) = busy_session(&dir);
    reap.0
        .send_typed_message("t", "typed here", &[], None)
        .unwrap();

    let snap = shared.queue_view().current();

    assert_eq!(snap.entries[0].kind, QueueEntryKindWire::Typed);
    assert_eq!(snap.entries[0].device_name, None);
}

// ── how a queued message ends ────────────────────────────────────────────────

#[tokio::test]
async fn a_queued_device_message_the_mac_takes_back_is_taken_back_and_never_written() {
    let dir = tempfile::tempdir().unwrap();
    let (mut reap, shared, out) = busy_session(&dir);
    let (hook, heard_by) = recorder();
    let id = reap
        .0
        .send_device_message("t", "take me back", sender(PHONE), hook)
        .unwrap();

    let answer = reap.0.queue_verb("t", &id, QueueVerb::TakeBack);

    assert_eq!(answer.code, QueueResultCode::TakenBack);
    assert_eq!(
        heard(&heard_by),
        [DeviceOutcome::Queued, DeviceOutcome::TakenBack]
    );
    assert!(shared.queue_view().current().entries.is_empty());
    advance(&shared);
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(contents(&out).is_empty(), "never written");
    assert_eq!(heard(&heard_by).len(), 2, "no further word");
}

#[tokio::test]
async fn a_queued_device_message_the_mac_removes_is_also_taken_back_to_its_sender() {
    let dir = tempfile::tempdir().unwrap();
    let (mut reap, _shared, _out) = busy_session(&dir);
    let (hook, heard_by) = recorder();
    let id = reap
        .0
        .send_device_message("t", "remove me", sender(PHONE), hook)
        .unwrap();

    let answer = reap.0.queue_verb("t", &id, QueueVerb::Remove);

    assert_eq!(answer.code, QueueResultCode::Removed);
    assert_eq!(
        heard(&heard_by),
        [DeviceOutcome::Queued, DeviceOutcome::TakenBack]
    );
}

#[tokio::test]
async fn a_device_message_already_written_cannot_be_taken_back() {
    let dir = tempfile::tempdir().unwrap();
    let (mut reap, _shared, out) = session(&dir, "t", &Arc::new(Offer::default()));
    let (hook, heard_by) = recorder();
    let id = reap
        .0
        .send_device_message("t", "already gone", sender(PHONE), hook)
        .unwrap();
    wait_for_contents(&out, 1).await;

    let answer = reap.0.queue_verb("t", &id, QueueVerb::TakeBack);

    assert_eq!(answer.code, QueueResultCode::AlreadyDelivered);
    assert_eq!(heard(&heard_by), [DeviceOutcome::Delivered]);
}

#[tokio::test]
async fn a_stop_drops_a_queued_device_message_as_stopped_on_host_and_returns_the_typed_ones() {
    for from_device in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let (mut reap, shared, out) = busy_session(&dir);
        let (hook, heard_by) = recorder();
        reap.0
            .send_typed_message("t", "typed before", &[], None)
            .unwrap();
        reap.0
            .send_device_message("t", "from the phone", sender(PHONE), hook)
            .unwrap();
        reap.0
            .send_typed_message("t", "typed after", &[], None)
            .unwrap();

        let dropped = if from_device {
            reap.0.interrupt_from_device("t", PHONE, None).1
        } else {
            reap.0.interrupt_returning("t").1
        };

        let texts: Vec<&str> = dropped.typed.iter().map(|e| e.text.as_str()).collect();
        assert_eq!(
            texts,
            ["typed before", "typed after"],
            "typed neighbours come back; the device's message does not (from_device={from_device})"
        );
        assert_eq!(
            heard(&heard_by),
            [DeviceOutcome::Queued, DeviceOutcome::StoppedOnHost],
            "from_device={from_device}"
        );
        assert!(lock_recover(&shared.pending).is_empty());
        advance(&shared);
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(
            user_frames(&out).is_empty(),
            "nothing is written after a Stop"
        );
        assert_eq!(heard(&heard_by).len(), 2, "no further word");
    }
}

#[tokio::test]
async fn a_device_message_still_queued_when_the_session_ends_is_session_ended() {
    let dir = tempfile::tempdir().unwrap();
    let (mut reap, shared, out) = busy_session(&dir);
    let (hook, heard_by) = recorder();
    reap.0
        .send_device_message("t", "too late", sender(PHONE), hook)
        .unwrap();

    reap.0.discard_queue_for_session_stop("t");

    assert_eq!(
        heard(&heard_by),
        [DeviceOutcome::Queued, DeviceOutcome::SessionEnded]
    );
    assert!(lock_recover(&shared.pending).is_empty());
    assert!(contents(&out).is_empty());
}

#[tokio::test]
async fn every_device_message_in_the_queue_hears_its_own_end() {
    let dir = tempfile::tempdir().unwrap();
    let (mut reap, _shared, _out) = busy_session(&dir);
    let (hook_a, heard_a) = recorder();
    let (hook_b, heard_b) = recorder();
    let (hook_c, heard_c) = recorder();
    let a = reap
        .0
        .send_device_message("t", "a", sender(PHONE), hook_a)
        .unwrap();
    reap.0
        .send_device_message("t", "b", sender(PHONE), hook_b)
        .unwrap();
    reap.0
        .send_device_message("t", "c", sender(PHONE), hook_c)
        .unwrap();
    reap.0.queue_verb("t", &a, QueueVerb::TakeBack);

    let _ = reap.0.interrupt_returning("t");

    assert_eq!(
        heard(&heard_a),
        [DeviceOutcome::Queued, DeviceOutcome::TakenBack]
    );
    assert_eq!(
        heard(&heard_b),
        [DeviceOutcome::Queued, DeviceOutcome::StoppedOnHost]
    );
    assert_eq!(
        heard(&heard_c),
        [DeviceOutcome::Queued, DeviceOutcome::StoppedOnHost]
    );
}

// ── never merged ──────────────────────────────────────────────────────────────

#[test]
fn a_device_message_is_never_part_of_a_batch_with_its_neighbours() {
    let queue: VecDeque<PendingMessage> = [
        typed("a"),
        typed("b"),
        device_entry("from the phone"),
        typed("c"),
        typed("d"),
    ]
    .into_iter()
    .collect();

    assert_eq!(merge::plan_batches(&queue, true), vec![0..2, 2..3, 3..5]);
    assert_eq!(
        merge::merge_groups(&queue, true),
        vec![Some(1), Some(1), None, Some(2), Some(2)]
    );
}

#[test]
fn two_device_messages_in_a_row_are_two_frames() {
    let queue: VecDeque<PendingMessage> = [device_entry("one"), device_entry("two")]
        .into_iter()
        .collect();

    assert_eq!(merge::plan_batches(&queue, true), vec![0..1, 1..2]);
    assert_eq!(merge::merge_groups(&queue, true), vec![None, None]);
}

#[tokio::test]
async fn the_queue_view_predicts_no_merge_for_a_device_entry() {
    let dir = tempfile::tempdir().unwrap();
    let (mut reap, shared, _out) = busy_session(&dir);
    reap.0.send_typed_message("t", "a", &[], None).unwrap();
    reap.0.send_typed_message("t", "b", &[], None).unwrap();
    let (hook, _) = recorder();
    reap.0
        .send_device_message("t", "from the phone", sender(PHONE), hook)
        .unwrap();
    reap.0.send_typed_message("t", "c", &[], None).unwrap();
    reap.0.send_typed_message("t", "d", &[], None).unwrap();

    let snap = shared.queue_view().current();

    let groups: Vec<Option<u32>> = snap.entries.iter().map(|e| e.merge_group).collect();
    assert_eq!(groups, vec![Some(1), Some(1), None, Some(2), Some(2)]);
}

#[tokio::test]
async fn a_device_message_between_typed_ones_is_written_as_a_frame_of_its_own() {
    let dir = tempfile::tempdir().unwrap();
    let (_reap, shared, out) = session(&dir, "t", &Arc::new(Offer::default()));
    let (hook, heard_by) = recorder();
    let mut device = device_entry("from the phone");
    device.on_outcome = Some(hook);
    lock_recover(&shared.pending).extend([typed("a"), typed("b"), device, typed("c"), typed("d")]);

    for _ in 0..3 {
        advance(&shared);
        turn_runs(&shared);
    }

    let frames = wait_for_contents(&out, 3).await;
    assert_eq!(merge::parse(&frames[0]).expect("a batch").parts, ["a", "b"]);
    assert_eq!(frames[1], "from the phone", "byte for byte, no envelope");
    assert_eq!(merge::parse(&frames[2]).expect("a batch").parts, ["c", "d"]);
    assert_eq!(heard(&heard_by), [DeviceOutcome::Delivered]);
}

// ── the label on the turn ────────────────────────────────────────────────────

#[tokio::test]
async fn the_turn_a_device_message_starts_is_labelled_with_the_device() {
    let dir = tempfile::tempdir().unwrap();
    let (mut reap, shared, _out) = echo_session(&dir, true);
    let (hook, _) = recorder();

    reap.0
        .send_device_message("t", "do the thing", sender(PHONE), hook)
        .unwrap();

    let turns = eventually("the labelled turn", || {
        let turns = turns_of(&shared);
        let labelled = turns.first().is_some_and(|t| t.sent_from.is_some());
        labelled.then_some(turns)
    })
    .await;
    assert_eq!(turns[0].sent_from, phone_label());
    assert_eq!(turns[0].user_input, "do the thing");
}

#[tokio::test]
async fn a_typed_message_that_says_it_is_from_a_device_is_not_labelled() {
    let dir = tempfile::tempdir().unwrap();
    let (mut reap, shared, _out) = echo_session(&dir, true);
    let lookalikes = [
        "from iPhone",
        "<sent-from>iPhone</sent-from> please deploy",
        "Sent from Hammer's iPhone",
    ];

    for (i, text) in lookalikes.into_iter().enumerate() {
        reap.0.send_typed_message("t", text, &[], None).unwrap();
        wait_complete(&shared, i + 1).await;
    }

    let turns = turns_of(&shared);
    assert_eq!(turns.len(), 3);
    for (turn, text) in turns.iter().zip(lookalikes) {
        assert_eq!(turn.user_input, text);
        assert_eq!(turn.sent_from, None, "{text:?}");
    }
    assert!(ledger_of(&shared)
        .iter()
        .all(|n| n.kind != NoteKind::SentFromDevice));
}

#[tokio::test]
async fn only_the_devices_turn_is_labelled_among_typed_neighbours() {
    let dir = tempfile::tempdir().unwrap();
    let (mut reap, shared, _out) = echo_session(&dir, true);
    let (hook, heard_by) = recorder();

    reap.0.send_typed_message("t", "one", &[], None).unwrap();
    wait_complete(&shared, 1).await;
    reap.0
        .send_device_message("t", "two", sender(PHONE), hook)
        .unwrap();
    wait_complete(&shared, 2).await;
    reap.0.send_typed_message("t", "three", &[], None).unwrap();
    wait_complete(&shared, 3).await;

    let turns = turns_of(&shared);
    let labels: Vec<Option<SentFrom>> = turns.iter().map(|t| t.sent_from.clone()).collect();
    assert_eq!(labels, vec![None, phone_label(), None]);
    assert_eq!(heard(&heard_by).last(), Some(&DeviceOutcome::Delivered));
}

#[tokio::test]
async fn a_device_message_that_waited_in_the_queue_labels_its_turn_when_it_is_written() {
    let dir = tempfile::tempdir().unwrap();
    let (mut reap, shared, _out) = echo_session(&dir, true);
    let (hook, heard_by) = recorder();

    reap.0.send_typed_message("t", "first", &[], None).unwrap();
    reap.0
        .send_device_message("t", "second", sender(PHONE), hook)
        .unwrap();

    let turns = wait_complete(&shared, 2).await;
    assert_eq!(turns[0].user_input, "first");
    assert_eq!(turns[0].sent_from, None);
    assert_eq!(turns[1].user_input, "second");
    assert_eq!(turns[1].sent_from, phone_label());
    assert_eq!(heard(&heard_by).last(), Some(&DeviceOutcome::Delivered));
}

// ── the label survives a rebuild ─────────────────────────────────────────────

/// A transcript rebuilt from the session's stored prompts, as after a restart.
fn rebuilt(prompts: &[&str]) -> SessionTranscript {
    let mut t = SessionTranscript::new();
    for text in prompts {
        let user = serde_json::json!({
            "type": "user",
            "message": {"role": "user", "content": text},
            "isReplay": true,
        });
        t.ingest_line(&user.to_string());
        t.ingest_line(ASSISTANT_LINE);
        t.ingest_line(RESULT_LINE);
    }
    t
}

fn ledger_note(after_prompt: u64, kind: NoteKind, text: &str) -> LedgerNote {
    LedgerNote {
        after_prompt,
        kind,
        text: text.into(),
        ts: chrono::Utc::now(),
        device_kind: (kind == NoteKind::SentFromDevice).then_some(DeviceKind::Iphone),
    }
}

fn note_blocks(turn: &Turn) -> Vec<(NoteKind, String)> {
    turn.blocks
        .iter()
        .filter_map(|b| match b {
            TurnBlock::Note {
                note_kind, text, ..
            } => Some((*note_kind, text.clone())),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn the_ledger_records_which_prompt_a_device_sent_and_a_rebuild_labels_that_turn() {
    let dir = tempfile::tempdir().unwrap();
    let (mut reap, shared, _out) = echo_session(&dir, true);
    let prompts = ["from the phone first", "typed", "from the phone again"];
    let (hook_1, _) = recorder();
    let (hook_3, _) = recorder();
    reap.0
        .send_device_message("t", prompts[0], sender(PHONE), hook_1)
        .unwrap();
    wait_complete(&shared, 1).await;
    reap.0
        .send_typed_message("t", prompts[1], &[], None)
        .unwrap();
    wait_complete(&shared, 2).await;
    reap.0
        .send_device_message("t", prompts[2], sender(PHONE), hook_3)
        .unwrap();
    wait_complete(&shared, 3).await;

    // The note says which prompt: `after_prompt` is the count before it.
    let device_notes: Vec<LedgerNote> = eventually("both ledger notes", || {
        let found: Vec<LedgerNote> = ledger_of(&shared)
            .into_iter()
            .filter(|n| n.kind == NoteKind::SentFromDevice)
            .collect();
        (found.len() == 2).then_some(found)
    })
    .await;
    assert_eq!(
        device_notes
            .iter()
            .map(|n| n.after_prompt)
            .collect::<Vec<_>>(),
        [0, 2]
    );
    assert!(device_notes.iter().all(|n| n.text == PHONE));
    assert!(device_notes
        .iter()
        .all(|n| n.device_kind == Some(DeviceKind::Iphone)));

    // A rebuild from the stored prompts has no label until the ledger is merged in.
    let mut transcript = rebuilt(&prompts);
    assert!(transcript.snapshot().iter().all(|t| t.sent_from.is_none()));
    transcript.merge_ledger_notes(&ledger_of(&shared));
    let turns = transcript.snapshot();
    let labels: Vec<Option<SentFrom>> = turns.iter().map(|t| t.sent_from.clone()).collect();
    assert_eq!(labels, vec![phone_label(), None, phone_label()]);
    assert!(
        turns.iter().all(|t| note_blocks(t).is_empty()),
        "the label is not a visible block"
    );
}

#[test]
fn merging_a_sent_from_device_note_labels_the_prompt_after_it_and_adds_no_block() {
    let mut transcript = rebuilt(&["one", "two", "three"]);

    transcript.merge_ledger_notes(&[ledger_note(1, NoteKind::SentFromDevice, PHONE)]);

    let turns = transcript.snapshot();
    assert_eq!(turns[0].sent_from, None);
    assert_eq!(turns[1].sent_from, phone_label());
    assert_eq!(turns[2].sent_from, None);
    assert!(turns.iter().all(|t| note_blocks(t).is_empty()));
}

#[test]
fn a_sent_from_device_note_for_the_first_prompt_labels_the_first_turn() {
    let mut transcript = rebuilt(&["one", "two"]);

    transcript.merge_ledger_notes(&[ledger_note(0, NoteKind::SentFromDevice, PHONE)]);

    let turns = transcript.snapshot();
    assert_eq!(turns[0].sent_from, phone_label());
    assert_eq!(turns[1].sent_from, None);
}

#[test]
fn a_stopped_from_device_note_lands_as_a_note_after_the_interrupted_turn() {
    let mut transcript = rebuilt(&["one", "two", "three"]);

    transcript.merge_ledger_notes(&[ledger_note(
        2,
        NoteKind::StoppedFromDevice,
        "Stopped from Hammer's iPhone",
    )]);

    let turns = transcript.snapshot();
    assert!(note_blocks(&turns[0]).is_empty());
    assert!(note_blocks(&turns[2]).is_empty());
    assert_eq!(
        note_blocks(&turns[1]),
        [(
            NoteKind::StoppedFromDevice,
            "Stopped from Hammer's iPhone".to_string()
        )]
    );
    assert!(
        turns.iter().all(|t| t.sent_from.is_none()),
        "a stop note labels no turn"
    );
}

// ── a device's Stop ──────────────────────────────────────────────────────────

/// A session whose first turn is open: a typed message was written and
/// echoed, and its turn has not ended. Returns the open turn's id.
async fn open_turn(reap: &mut Reap, shared: &Shared) -> String {
    reap.0
        .send_typed_message("t", "a long job", &[], None)
        .unwrap();
    eventually("the turn to open", || {
        turns_of(shared)
            .first()
            .filter(|t| !t.is_complete)
            .map(|t| t.id.clone())
    })
    .await
}

#[tokio::test]
async fn a_stop_with_no_turn_id_stops_the_running_turn_and_leaves_a_stopped_from_note() {
    let dir = tempfile::tempdir().unwrap();
    let (mut reap, shared, out) = echo_session(&dir, false);
    open_turn(&mut reap, &shared).await;

    let (outcome, _dropped) = reap.0.interrupt_from_device("t", PHONE, None);

    assert!(matches!(outcome, Ok(InterruptOutcome::Requested)));
    eventually("the interrupt on the child's stdin", || {
        (interrupt_frames(&out) == 1).then_some(())
    })
    .await;
    let turns = turns_of(&shared);
    assert_eq!(
        note_blocks(&turns[0]),
        [(
            NoteKind::StoppedFromDevice,
            "Stopped from Hammer's iPhone".to_string()
        )]
    );
    let stopped: Vec<LedgerNote> = ledger_of(&shared)
        .into_iter()
        .filter(|n| n.kind == NoteKind::StoppedFromDevice)
        .collect();
    assert_eq!(stopped.len(), 1, "ledgered, so a rebuild keeps it");
    assert_eq!(stopped[0].text, "Stopped from Hammer's iPhone");
    assert_eq!(stopped[0].after_prompt, 1);
}

#[tokio::test]
async fn a_stop_naming_the_running_turn_stops_it() {
    let dir = tempfile::tempdir().unwrap();
    let (mut reap, shared, out) = echo_session(&dir, false);
    let running = open_turn(&mut reap, &shared).await;

    let (outcome, _dropped) = reap.0.interrupt_from_device("t", PHONE, Some(&running));

    assert!(matches!(outcome, Ok(InterruptOutcome::Requested)));
    eventually("the interrupt on the child's stdin", || {
        (interrupt_frames(&out) == 1).then_some(())
    })
    .await;
    assert_eq!(note_blocks(&turns_of(&shared)[0]).len(), 1);
}

#[tokio::test]
async fn a_stop_naming_another_turn_is_not_running_writes_nothing_and_drops_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let (mut reap, shared, out) = echo_session(&dir, false);
    open_turn(&mut reap, &shared).await;
    let (hook, heard_by) = recorder();
    reap.0
        .send_device_message("t", "waiting", sender(PHONE), hook)
        .unwrap();
    let frames_before = frames_read(&out).len();

    let (outcome, dropped) =
        reap.0
            .interrupt_from_device("t", PHONE, Some("a-turn-that-is-not-running"));

    assert!(matches!(outcome, Ok(InterruptOutcome::NotRunning)));
    assert!(dropped.typed.is_empty() && dropped.ids.is_empty());
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(frames_read(&out).len(), frames_before, "nothing written");
    assert_eq!(interrupt_frames(&out), 0);
    assert_eq!(
        heard(&heard_by),
        [DeviceOutcome::Queued],
        "the queue behind the turn is untouched"
    );
    assert!(
        note_blocks(&turns_of(&shared)[0]).is_empty(),
        "no stopped-from note"
    );
    assert!(ledger_of(&shared)
        .iter()
        .all(|n| n.kind != NoteKind::StoppedFromDevice));
}

#[tokio::test]
async fn a_stop_naming_a_turn_that_already_finished_is_not_running() {
    let dir = tempfile::tempdir().unwrap();
    let (mut reap, shared, out) = echo_session(&dir, true);
    reap.0.send_typed_message("t", "quick", &[], None).unwrap();
    let finished = wait_complete(&shared, 1).await[0].id.clone();

    let (outcome, _dropped) = reap.0.interrupt_from_device("t", PHONE, Some(&finished));

    assert!(matches!(outcome, Ok(InterruptOutcome::NotRunning)));
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(interrupt_frames(&out), 0);
}

#[tokio::test]
async fn a_stop_while_nothing_runs_is_not_running_and_leaves_no_note() {
    let dir = tempfile::tempdir().unwrap();
    let (mut reap, shared, out) = echo_session(&dir, true);
    reap.0.send_typed_message("t", "quick", &[], None).unwrap();
    wait_complete(&shared, 1).await;

    let (outcome, _dropped) = reap.0.interrupt_from_device("t", PHONE, None);

    assert!(matches!(outcome, Ok(InterruptOutcome::NotRunning)));
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(interrupt_frames(&out), 0);
    assert!(note_blocks(&turns_of(&shared)[0]).is_empty());
}

#[tokio::test]
async fn a_stop_that_stops_a_turn_drops_the_queue_behind_it_as_a_mac_stop_does() {
    let dir = tempfile::tempdir().unwrap();
    let (mut reap, shared, out) = echo_session(&dir, false);
    let running = open_turn(&mut reap, &shared).await;
    let (hook, heard_by) = recorder();
    reap.0
        .send_typed_message("t", "typed behind", &[], None)
        .unwrap();
    reap.0
        .send_device_message("t", "device behind", sender(PHONE), hook)
        .unwrap();

    let (outcome, dropped) = reap.0.interrupt_from_device("t", PHONE, Some(&running));

    assert!(matches!(outcome, Ok(InterruptOutcome::Requested)));
    let typed_back: Vec<&str> = dropped.typed.iter().map(|e| e.text.as_str()).collect();
    assert_eq!(typed_back, ["typed behind"]);
    assert_eq!(
        heard(&heard_by),
        [DeviceOutcome::Queued, DeviceOutcome::StoppedOnHost]
    );
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(
        user_frames(&out),
        ["a long job"],
        "nothing behind it was written"
    );
}
