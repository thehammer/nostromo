//! A turn that failed because Claude could not sign in: hold its message, pause
//! the session's queue, and send the message again exactly once after the login
//! changes (or when the verified app asks).
//!
//! The state lives in each session's [`LoginLink`] cell, a **leaf lock** (see
//! [`Shared`]): the reader thread makes the hold when a turn ends in an auth
//! failure (`on_turn_end`), the manager resends or discards it (`resend_held`,
//! `discard_held`), and `send_user_message` and `step` only ever ask whether the
//! session is paused. The coordinator (`ipc::claude_login`) reads the holds
//! through the manager to tell clients and to watch the credential.
//!
//! Nothing here logs or stores message text, error text, a credential stamp or
//! `security` output: the held frame is kept in memory only (a daemon restart
//! forgets it, like `pending`).

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use anyhow::Result;
use chrono::{DateTime, SecondsFormat, Utc};
use tracing::{info, warn};
use uuid::Uuid;

use super::merge;
use super::queue::EntryKind;
use super::{
    advance, lock_recover, resolve_claude, unreadable_images_note, write_batch_frame,
    write_user_frame, PendingMessage, SessionEvent, SessionManager, Shared, TurnAuthor, TurnNote,
};
use crate::ipc::auth_failure::TurnAuthOutcome;
use crate::ipc::claude_login::{
    CredentialStamp, LoginCoordinator, AUTO_RESEND_TTL, MAX_AUTO_RESENDS,
};
use crate::ipc::protocol::{
    ClaudeLoginPhase, ClaudeLoginSession, ClaudeLoginWatch, HeldEntryWire, QueueReturnedEntry,
    ServerMsg,
};
use crate::ipc::stream_json::{
    local_command, parse_mother_origin, parse_pr_notice_origin, parse_review_request_origin,
    parse_subscription_origin, parse_terminal_origin, strip_nostromo_note, SessionState,
    TurnOrigin, TASK_NOTIFICATION_OPEN,
};

/// What asked for a held message to be sent again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResendTrigger {
    /// The credential changed. `stamp` is what the watch saw now (never logged).
    /// Allowed only for a resendable hold, younger than `AUTO_RESEND_TTL`, with
    /// fewer than `MAX_AUTO_RESENDS` attempts, and at most once per stamp.
    Keychain { stamp: String },
    /// A human pressed Retry. Allowed whatever the hold's age, attempts or kind.
    Manual,
}

impl ResendTrigger {
    fn id(&self) -> &'static str {
        match self {
            ResendTrigger::Keychain { .. } => "keychain",
            ResendTrigger::Manual => "manual",
        }
    }
}

/// What [`SessionManager::resend_held`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResendOutcome {
    /// The held message was written again (after a restart, when it came to that).
    Resent,
    /// Nothing changed: no such hold, not waiting, or this trigger may not resend it.
    NoOp,
    /// Not now (a turn or a model switch is running, or the write failed); asking
    /// again later may succeed.
    Busy,
    /// The session had to be restarted first and could not be: the hold is kept
    /// on the downed session, and the supervisor retries the respawn.
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HoldPhase {
    /// The message is held and waits for the login.
    Held,
    /// It was written again; its turn has not ended.
    Resending,
}

/// One session's hold: the message of a turn that failed to authenticate (or,
/// with no `frame`, a pause that has nothing to send again).
pub(super) struct Hold {
    id: String,
    /// The exact frame that was written, note prefix included.
    frame: Option<PendingMessage>,
    phase: HoldPhase,
    /// A resend repeats nothing: the turn did no real work and the daemon wrote its message.
    resendable: bool,
    failed_at: DateTime<Utc>,
    failed_instant: tokio::time::Instant,
    /// The credential when the turn failed; `None` until the watch could say.
    stamp_at_failure: Option<String>,
    /// The latest changed stamp already logged, so the change is reported once.
    noticed_stamp: Option<String>,
    /// The stamp the latest keychain-triggered attempt was made on.
    last_attempt_stamp: Option<String>,
    attempts: u8,
    /// The session process was already restarted for this message.
    escalated: bool,
    /// The last resend failed after the credential had changed: the live process
    /// may have cached the old one, so one restart is due.
    escalation_due: bool,
}

/// The baseline of a hold whose credential was already rewritten when it was
/// first looked at: it sorts before every real stamp, so the next look sees a change.
const BEFORE_ANY_STAMP: &str = "";

/// The stamp a hold that failed at `failed_at` should treat as "the credential
/// the turn failed under", given the first stamp `seen` for it. The stamp is the
/// credential's own modification time (`20261018200418Z`, see `parse_mdat`), so
/// when it is later than the failure the user signed in before the probe or the
/// poller got to look: adopting that stamp would hide the sign-in forever, so the
/// baseline is [`BEFORE_ANY_STAMP`] instead and the change is acted on. A stamp
/// that is not a timestamp, or is not later (to the second), is adopted as is.
///
/// The comparison is to the second: a sign-in in the same second as the failure
/// is not told apart from the credential the turn failed under, so that one
/// sign-in is missed (the hold waits for the next change). The credential's
/// stamp has no finer grain to compare against.
fn baseline_for(seen: &str, failed_at: DateTime<Utc>) -> String {
    let written = chrono::NaiveDateTime::parse_from_str(seen, "%Y%m%d%H%M%SZ").map(|t| t.and_utc());
    match written {
        Ok(written) if written.timestamp() > failed_at.timestamp() => BEFORE_ANY_STAMP.to_owned(),
        _ => seen.to_owned(),
    }
}

impl Hold {
    /// The credential at the failure is not known yet: it is looked at off the
    /// reader (`capture_stamp`), or adopted by the poller.
    fn first(frame: Option<PendingMessage>, turn_resendable: bool) -> Self {
        Self {
            id: Uuid::new_v4().to_string(),
            resendable: frame.is_some() && turn_resendable,
            frame,
            phase: HoldPhase::Held,
            failed_at: Utc::now(),
            failed_instant: tokio::time::Instant::now(),
            stamp_at_failure: None,
            noticed_stamp: None,
            last_attempt_stamp: None,
            attempts: 0,
            escalated: false,
            escalation_due: false,
        }
    }

    /// The resent message failed to authenticate again: a new hold, so a late
    /// duplicate Retry that names the old id does nothing.
    fn failed_again(self, turn_resendable: bool) -> Self {
        let resendable = self.frame.is_some() && turn_resendable;
        Self {
            id: Uuid::new_v4().to_string(),
            resendable,
            phase: HoldPhase::Held,
            stamp_at_failure: None,
            noticed_stamp: None,
            escalation_due: resendable && self.last_attempt_stamp.is_some() && !self.escalated,
            ..self
        }
    }

    /// What a replacement process inherits: the message is held again. A message
    /// that was being resent had already been written to the old process, which
    /// may have acted on it before it died, so it is not resent by itself again
    /// (only a human's Retry sends it): never twice without someone looking.
    pub(super) fn for_respawn(mut self) -> Self {
        if self.phase == HoldPhase::Resending {
            self.resendable = false;
            self.escalation_due = false;
        }
        self.phase = HoldPhase::Held;
        self
    }

    fn phase_on_wire(&self) -> ClaudeLoginPhase {
        match (&self.frame, self.phase, self.resendable) {
            (None, ..) => ClaudeLoginPhase::PausedNoHold,
            (Some(_), HoldPhase::Resending, _) => ClaudeLoginPhase::Resending,
            (Some(_), HoldPhase::Held, true) => ClaudeLoginPhase::Waiting,
            (Some(_), HoldPhase::Held, false) => ClaudeLoginPhase::NotResendable,
        }
    }

    fn allows(&self, trigger: &ResendTrigger) -> bool {
        match trigger {
            ResendTrigger::Manual => true,
            ResendTrigger::Keychain { stamp } => {
                self.resendable
                    && self.failed_instant.elapsed() < AUTO_RESEND_TTL
                    && self.attempts < MAX_AUTO_RESENDS
                    && (self.escalation_due
                        || (self.stamp_at_failure.as_deref() != Some(stamp)
                            && self.last_attempt_stamp.as_deref() != Some(stamp)))
            }
        }
    }
}

/// Written-but-unbound frames kept at most; the session writes one message per
/// idle moment, so a longer line means echoes are being lost.
const MAX_WRITTEN: usize = 4;

/// A frame the daemon wrote, waiting for the echo that starts its turn.
struct Written {
    msg: PendingMessage,
    /// The tracker note the frame carries, committed the moment the message
    /// binds to its turn (the agent has it from then on); dropped
    /// (uncommitted) whenever the message is lost or never bound.
    note: Option<Box<dyn TurnNote>>,
}

#[derive(Default)]
struct LoginCell {
    /// The frames written and not yet bound to a turn, oldest first. The CLI
    /// echoes them in the order they were written. More than one can wait
    /// when the CLI runs a turn of its own between a write and its echo, and
    /// the session writes again. An echo binds the first frame its text
    /// matches and drops the frames in front of it as stale (never echoed);
    /// when nothing matches, or an undecidable frame comes first, it binds the
    /// front. See [`on_echo_turn_started`].
    written: VecDeque<Written>,
    /// The frame that started the turn now running.
    bound: Option<PendingMessage>,
    hold: Option<Hold>,
}

/// A session's login state, shared with its reader thread.
pub(super) struct LoginLink {
    cell: Mutex<LoginCell>,
    coordinator: Option<Arc<LoginCoordinator>>,
}

impl LoginLink {
    pub(super) fn new(coordinator: Option<Arc<LoginCoordinator>>) -> Arc<Self> {
        Arc::new(Self {
            cell: Mutex::new(LoginCell::default()),
            coordinator,
        })
    }

    /// Is the session paused for a sign-in? A leaf lock: callable under `state`.
    pub(super) fn paused(&self) -> bool {
        lock_recover(&self.cell).hold.is_some()
    }

    /// Hold a replacement process's carried hold (before it is advanced).
    pub(super) fn restore(&self, hold: Hold) {
        lock_recover(&self.cell).hold = Some(hold);
        self.notify();
    }

    /// The session is gone (stopped, or the crash-loop guard gave up on it): it
    /// waits for no sign-in, and neither the held message nor anything written
    /// but not yet bound to a turn outlives it.
    pub(super) fn clear(&self) {
        let old = std::mem::take(&mut *lock_recover(&self.cell));
        crate::ipc::act::image_staging::remove(&cell_staged_files(&old));
    }

    /// Delete the staged pictures of every device message this link still
    /// holds (daemon shutdown: nothing here outlives the process).
    pub(super) fn release_staged_files(&self) {
        let files = cell_staged_files(&lock_recover(&self.cell));
        crate::ipc::act::image_staging::remove(&files);
    }

    /// Stop was pressed: drop the hold unless its message is being resent (that
    /// turn's interrupted end clears it). True when a hold was dropped.
    ///
    /// `Some` when a hold was dropped: the typed message(s) it held (as typed,
    /// no note in front; a merged frame as its parts), if it held any.
    pub(super) fn discard_for_stop(&self) -> Option<Vec<QueueReturnedEntry>> {
        let mut cell = lock_recover(&self.cell);
        if cell
            .hold
            .as_ref()
            .is_some_and(|h| h.phase != HoldPhase::Resending)
        {
            let hold = cell.hold.take()?;
            // A device's message is not handed back: its pictures go with it.
            if let Some(frame) = &hold.frame {
                crate::ipc::act::image_staging::remove(&staged_files(frame));
            }
            return Some(hold.frame.map(returned_entries).unwrap_or_default());
        }
        None
    }

    /// Take the hold's typed message(s) out of the hold for a session stop
    /// (the caller holds `state`): the same entries Stop returns.
    pub(super) fn take_held_entries(&self) -> Vec<QueueReturnedEntry> {
        let mut cell = lock_recover(&self.cell);
        match cell.hold.take() {
            Some(hold)
                if hold.phase == HoldPhase::Held
                    && hold
                        .frame
                        .as_ref()
                        .is_some_and(|f| matches!(f.kind, EntryKind::Typed { .. })) =>
            {
                hold.frame.map(returned_entries).unwrap_or_default()
            }
            other => {
                // A held device message is not handed back; the session is
                // ending, so its pictures go.
                if let Some(frame) = other.as_ref().and_then(|h| h.frame.as_ref()) {
                    crate::ipc::act::image_staging::remove(&staged_files(frame));
                }
                cell.hold = other;
                Vec::new()
            }
        }
    }

    /// The typed message the hold keeps, for the queue view: only while it is
    /// held (a resend has written it again), and never one the app or the
    /// daemon wrote.
    pub(super) fn held_entry(&self) -> Option<HeldEntryWire> {
        let cell = lock_recover(&self.cell);
        let hold = cell.hold.as_ref()?;
        let frame = hold.frame.as_ref()?;
        if hold.phase != HoldPhase::Held || !matches!(frame.kind, EntryKind::Typed { .. }) {
            return None;
        }
        Some(HeldEntryWire {
            id: frame.id.clone(),
            hold_id: hold.id.clone(),
            can_take_back: true,
        })
    }

    /// Take the held typed message `id` out of the hold (the caller holds
    /// `state`). Its original text and images come back, never the frame's
    /// note prefix. `remove` discards the hold like `discard_held` does;
    /// otherwise the hold becomes a pause with nothing to resend. `None` when
    /// `id` is not the held typed message.
    pub(super) fn take_held(&self, id: &str, remove: bool) -> Option<(String, Vec<String>)> {
        let mut cell = lock_recover(&self.cell);
        let hold = cell.hold.as_mut()?;
        let frame = hold.frame.as_ref()?;
        if hold.phase != HoldPhase::Held
            || frame.id != id
            || !matches!(frame.kind, EntryKind::Typed { .. })
        {
            return None;
        }
        // A merged frame comes back as every text, a blank line apart, with
        // all the images in order (as Stop restore does).
        let taken = match &frame.batch {
            Some(batch) => (batch.joined_text(), batch.all_images()),
            None => (frame.original_text().to_owned(), frame.images.clone()),
        };
        if remove {
            cell.hold = None;
        } else {
            hold.frame = None;
            hold.resendable = false;
        }
        Some(taken)
    }

    /// Take the hold for a replacement process.
    pub(super) fn take_for_respawn(&self) -> Option<Hold> {
        lock_recover(&self.cell).hold.take().map(Hold::for_respawn)
    }

    pub(super) fn notify(&self) {
        if let Some(c) = &self.coordinator {
            c.changed();
        }
    }

    fn remember_written(&self, msg: &PendingMessage, note: Option<Box<dyn TurnNote>>) {
        let mut cell = lock_recover(&self.cell);
        cell.written.push_back(Written {
            msg: msg.clone(),
            note,
        });
        if cell.written.len() > MAX_WRITTEN {
            // Dropped with its note uncommitted. Tag only, never text.
            cell.written.pop_front();
            warn!("written frames over the cap: dropped the oldest unbound one");
        }
    }

    /// The write just made failed: forget that frame (the newest), not the
    /// ones before it that are still waiting for their echoes.
    fn forget_written(&self) {
        lock_recover(&self.cell).written.pop_back();
    }
}

/// The staged picture files of the device messages in `frame` (itself, or the
/// parts of a merged frame).
fn staged_files(frame: &PendingMessage) -> Vec<String> {
    let singles: Vec<&PendingMessage> = match &frame.batch {
        Some(batch) => batch.parts.iter().collect(),
        None => vec![frame],
    };
    singles
        .into_iter()
        .filter(|f| matches!(f.kind, EntryKind::Device { .. }))
        .flat_map(|f| f.images.iter().cloned())
        .collect()
}

/// The same for everything a cell keeps: the hold, the frames written and not
/// yet bound, and the bound one.
fn cell_staged_files(cell: &LoginCell) -> Vec<String> {
    cell.hold
        .iter()
        .filter_map(|h| h.frame.as_ref())
        .chain(cell.written.iter().map(|w| &w.msg))
        .chain(cell.bound.iter())
        .flat_map(staged_files)
        .collect()
}

/// The typed messages a dropped frame stands for: itself, or each part of a
/// merged frame (never a note in front); none for an app message.
fn returned_entries(frame: PendingMessage) -> Vec<QueueReturnedEntry> {
    let singles = match frame.batch {
        Some(batch) => batch.parts,
        None => vec![frame],
    };
    singles
        .into_iter()
        .filter(|f| matches!(f.kind, EntryKind::Typed { .. }))
        .map(|f| QueueReturnedEntry {
            id: f.id.clone(),
            text: f.original_text().to_owned(),
            images: f.images,
        })
        .collect()
}

// ── writing ────────────────────────────────────────────────────────────────────

/// Write `msg` verbatim as one user frame, remembering it as the message the
/// next turn will be bound to. It is remembered *before* the write: the CLI's
/// echo can reach the reader before the write returns. A failed write forgets it.
///
/// `note` is the tracker note the frame carries. The agent has it once the
/// frame binds to its turn: until then it is kept here, and dropped
/// uncommitted if the write fails or the session dies first. A turn that then
/// fails to authenticate keeps the commit: the held message is resent with the
/// note in its text.
pub(super) fn write_recorded(
    shared: &Shared,
    msg: &PendingMessage,
    note: Option<Box<dyn TurnNote>>,
) -> Result<()> {
    shared.login.remember_written(msg, note);
    let result = match &msg.batch {
        Some(batch) => {
            // Every physical write of a merged frame, a held resend included,
            // gets its own ledger record (boundary and count only, never text):
            // the CLI's session file gets one user line per write, and a
            // transcript rebuild uses one record per line to tell the frame from
            // a lone message imitating one. Delivery never waits on this: a
            // failure only costs the split on rebuild.
            merge::record_batch(shared, batch);
            write_batch_frame(&shared.stdin, &msg.text, batch)
        }
        None => write_user_frame(&shared.stdin, &msg.text, &msg.images),
    };
    if result.is_err() {
        shared.login.forget_written();
    }
    result
}

// ── the reader's side ──────────────────────────────────────────────────────────

/// The message carrying `note` bound to its turn: the agent has the note, so
/// the cursor moves now (not at turn end, or the agent acting on the note
/// would conflict with the very change it showed). The registry's lock is
/// taken with no login lock held.
fn commit_note(note: Option<Box<dyn TurnNote>>) {
    if let Some(note) = note {
        note.commit();
    }
}

/// A turn started: it belongs to the message the daemon last wrote, if any.
/// Returns who wrote that message (the turn's author; never read from the
/// prompt text).
#[cfg(test)]
pub(super) fn on_turn_started(shared: &Shared) -> TurnAuthor {
    bind_front(lock_recover(&shared.login.cell))
}

/// Bind the oldest written frame to the turn that started, commit its note
/// (the lock released first) and return its author.
fn bind_front(mut cell: std::sync::MutexGuard<'_, LoginCell>) -> TurnAuthor {
    let (bound, note) = take_front(&mut cell);
    cell.bound = bound;
    let author = TurnAuthor::of(cell.bound.as_ref());
    drop(cell);
    commit_note(note);
    author
}

/// The text of a replayed echo that started a turn.
pub(super) enum Echo<'a> {
    /// A user line: the prompt's text.
    Prompt(&'a str),
    /// A prompt-type slash command's echo, as its rebuilt `/name args` line.
    Command(&'a str),
}

/// What an echo says about one written frame.
#[derive(PartialEq, Eq)]
enum Verdict {
    /// The echo is this frame's.
    Match,
    /// The echo is surely not this frame's.
    NoMatch,
    /// Cannot be decided from the text.
    Unknown,
}

/// A frame's text as typed: no note prefix, trimmed.
fn frame_key(w: &Written) -> &str {
    strip_nostromo_note(w.msg.text.trim_start()).trim()
}

fn echo_verdict(w: &Written, echo: &Echo<'_>) -> Verdict {
    let key = frame_key(w);
    let text = match echo {
        Echo::Prompt(t) | Echo::Command(t) => t.trim(),
    };
    let verdict = |matched: bool| {
        if matched {
            Verdict::Match
        } else {
            Verdict::NoMatch
        }
    };
    if let Some(batch) = &w.msg.batch {
        return verdict(text.contains(&batch.boundary));
    }
    if let Some((name, args)) = local_command::split_typed_command(key) {
        // How the CLI echoes a typed command is not settled: never NoMatch.
        let same = match echo {
            Echo::Command(_) => text == local_command::command_line(&name, &args),
            Echo::Prompt(_) => text == key,
        };
        return if same {
            Verdict::Match
        } else {
            Verdict::Unknown
        };
    }
    if matches!(echo, Echo::Command(_)) {
        return Verdict::NoMatch;
    }
    if !w.msg.images.is_empty() {
        let note = unreadable_images_note(&[]);
        let note_open = note
            .trim_start()
            .split_once(':')
            .map_or("", |(open, _)| open);
        return verdict(
            text == key
                || text
                    .strip_prefix(key)
                    .is_some_and(|rest| rest.trim_start().starts_with(note_open)),
        );
    }
    verdict(text == key)
}

/// A replayed echo started a turn. It belongs to the first written frame its
/// text matches; the frames in front of that one were never echoed and are
/// dropped (their notes uncommitted). With no match, or an undecidable frame
/// first, it binds the front, as [`on_turn_started`] does. The text only picks
/// among the daemon's own records: the author comes from the record.
pub(super) fn on_echo_turn_started(shared: &Shared, tag: &str, echo: Echo<'_>) -> TurnAuthor {
    let mut cell = lock_recover(&shared.login.cell);
    if let Echo::Prompt(text) = echo {
        if is_notice_text(text) {
            return bind_notice_echo(cell, tag, text.trim());
        }
    }
    let mut stale = 0;
    let mut matched = false;
    for w in &cell.written {
        match echo_verdict(w, &echo) {
            Verdict::NoMatch => stale += 1,
            Verdict::Match => {
                matched = true;
                break;
            }
            Verdict::Unknown => break,
        }
    }
    if !matched {
        stale = 0;
    }
    drop(cell.written.drain(..stale));
    if stale > 0 {
        warn!(
            tag,
            dropped = stale,
            "written frames never echoed: dropped as stale"
        );
    }
    bind_front(cell)
}

/// Does `text` read as a daemon-written notice (a Mother job notice, a PR
/// notice, a review request, a subscription or a follow notice)?
fn is_notice_text(text: &str) -> bool {
    parse_mother_origin(text).is_some()
        || parse_pr_notice_origin(text).is_some()
        || parse_review_request_origin(text).is_some()
        || parse_subscription_origin(text).is_some()
        || matches!(
            parse_terminal_origin(text),
            Some(TurnOrigin::TerminalFollowNotice { .. })
        )
}

/// A frame the daemon's notice engine wrote (by its queue key).
fn is_notice_frame(w: &Written) -> bool {
    matches!(
        TurnAuthor::of(Some(&w.msg)),
        TurnAuthor::Injected { key, .. } if super::inject::notice_class(&key).is_some()
    )
}

/// A notice-shaped echo started a turn. It is a notice frame's (the first
/// whose text equals it, contains it or is contained in it: a folded echo), or
/// the exact echo of a frame someone typed or a device sent (a pasted notice);
/// the frames in front of that one were never echoed and are dropped. With no
/// such frame the turn binds nothing: a device's or a person's frame is never
/// taken for a notice by position, and stays at the front for its own echo.
fn bind_notice_echo(
    mut cell: std::sync::MutexGuard<'_, LoginCell>,
    tag: &str,
    text: &str,
) -> TurnAuthor {
    let at = cell.written.iter().position(|w| {
        if is_notice_frame(w) {
            let key = frame_key(w);
            key.contains(text) || text.contains(key)
        } else {
            echo_verdict(w, &Echo::Prompt(text)) == Verdict::Match
        }
    });
    let Some(stale) = at else {
        cell.bound = None;
        return TurnAuthor::of(None);
    };
    drop(cell.written.drain(..stale));
    if stale > 0 {
        warn!(
            tag,
            dropped = stale,
            "written frames never echoed: dropped as stale"
        );
    }
    bind_front(cell)
}

/// The oldest written frame and its note: the one the next echo belongs to.
fn take_front(cell: &mut LoginCell) -> (Option<PendingMessage>, Option<Box<dyn TurnNote>>) {
    match cell.written.pop_front() {
        Some(w) => (Some(w.msg), w.note),
        None => (None, None),
    }
}

/// The parts (as typed) of the merged frame the turn that just started was
/// bound to, if it was one. Read from the daemon's own record of what it wrote,
/// never from the prompt's text.
pub(super) fn bound_batch_parts(shared: &Shared) -> Option<Vec<String>> {
    let cell = lock_recover(&shared.login.cell);
    let batch = cell.bound.as_ref()?.batch.as_ref()?;
    Some(
        batch
            .parts
            .iter()
            .map(|p| p.original_text().to_owned())
            .collect(),
    )
}

/// The Act device that sent the message the turn that just started was bound
/// to, if a device sent it. Read only from the daemon's own record of what it
/// wrote (the queue entry's kind), never from the prompt's text.
pub(super) fn bound_device(shared: &Shared) -> Option<crate::ipc::stream_json::SentFrom> {
    let cell = lock_recover(&shared.login.cell);
    match &cell.bound.as_ref()?.kind {
        super::queue::EntryKind::Device {
            device_name,
            device_kind,
            ..
        } => Some(crate::ipc::stream_json::SentFrom {
            device_name: device_name.clone(),
            device_kind: *device_kind,
        }),
        _ => None,
    }
}

/// A turn the transcript read as a wake (`task_wake` origin) started. It is
/// the message the daemon last wrote only if that message's own text starts
/// with `<task-notification>` (a user or injected message that quotes one):
/// then the turn is that message's, as in [`on_turn_started`]. Otherwise the
/// CLI began it: the turn binds to nothing, and a message written meanwhile
/// stays waiting for its own turn. Decided from the daemon's own queue, never
/// from the turn's text alone.
pub(super) fn on_wake_turn_started(shared: &Shared) -> TurnAuthor {
    let mut cell = lock_recover(&shared.login.cell);
    let is_ours = cell.written.front().is_some_and(|w| {
        strip_nostromo_note(w.msg.text.trim_start())
            .trim_start()
            .starts_with(TASK_NOTIFICATION_OPEN)
    });
    let note = if is_ours {
        let (bound, note) = take_front(&mut cell);
        cell.bound = bound;
        note
    } else {
        cell.bound = None;
        None
    };
    let author = TurnAuthor::of(cell.bound.as_ref());
    drop(cell);
    commit_note(note);
    author
}

/// The text of the oldest message the daemon wrote that no turn has taken, when it is a typed slash
/// command (`/name …`), as the user typed it (the
/// daemon's `<nostromo-note>` prefix, if any, removed).
fn written_command_text(cell: &LoginCell) -> Option<String> {
    let text = strip_nostromo_note(cell.written.front()?.msg.text.trim_start()).trim();
    local_command::split_typed_command(text).map(|_| text.to_owned())
}

/// Is a typed slash command the daemon wrote still unanswered?
pub(super) fn has_unanswered_command(shared: &Shared) -> bool {
    written_command_text(&lock_recover(&shared.login.cell)).is_some()
}

/// A local command's record started. It answers the typed `/…` message the
/// daemon wrote, if one is waiting (that message is bound to it: its author is
/// the turn's, its text the turn's `user_input`); otherwise the CLI ran the
/// command itself and the turn binds to nothing. Returns the author and the
/// bound text.
pub(super) fn on_local_command_started(shared: &Shared) -> (TurnAuthor, Option<String>) {
    let mut cell = lock_recover(&shared.login.cell);
    let text = written_command_text(&cell);
    let note = if text.is_some() {
        let (bound, note) = take_front(&mut cell);
        cell.bound = bound;
        note
    } else {
        cell.bound = None;
        None
    };
    let author = TurnAuthor::of(cell.bound.as_ref());
    drop(cell);
    commit_note(note);
    (author, text)
}

/// The message the running turn is bound to, as a typed slash command (the
/// daemon's note prefix removed). `None` when it is not one.
pub(super) fn bound_command_text(shared: &Shared) -> Option<String> {
    let cell = lock_recover(&shared.login.cell);
    let text = strip_nostromo_note(cell.bound.as_ref()?.text.trim_start()).trim();
    local_command::split_typed_command(text).map(|_| text.to_owned())
}

/// A live user line without `isReplay` started a turn. Every echo of a stdin
/// write carries `isReplay` (`--replay-user-messages` is always passed), so
/// this line is the CLI's own (a scheduled prompt, a hook's text, a peer
/// message): it binds to nothing and never takes the message the daemon wrote,
/// which is still waiting for its own echo.
pub(super) fn on_cli_turn_started(shared: &Shared) -> TurnAuthor {
    let mut cell = lock_recover(&shared.login.cell);
    cell.bound = None;
    TurnAuthor::of(None)
}

/// The CLI echoed a line the host wrote that opens no turn (the harness line of
/// a typed slash command): the written message is spent, so nothing later can
/// bind it.
pub(super) fn on_unbound_echo(shared: &Shared) {
    let mut cell = lock_recover(&shared.login.cell);
    // The echoed line is a typed command's: the first one waiting. Frames in
    // front of it were never echoed. With none waiting, the oldest goes.
    let at = cell.written.iter().position(|w| {
        let key = frame_key(w);
        local_command::split_typed_command(key).is_some()
            || key.starts_with("<command-name>")
            || key.starts_with("<command-message>")
            || !w.msg.images.is_empty()
    });
    let stale = at.unwrap_or(0);
    if stale > 0 {
        warn!(
            dropped = stale,
            "written frames never echoed: dropped as stale"
        );
    }
    // Nothing may be waiting (a command the daemon did not write): spend
    // only what is there.
    let spent = (stale + 1).min(cell.written.len());
    cell.written.drain(..spent);
}

/// The turn that last started was a phantom (a replayed system entry), dropped
/// as the real prompt arrives: the message it took belongs to that prompt.
pub(super) fn on_turn_discarded(shared: &Shared) {
    let mut cell = lock_recover(&shared.login.cell);
    // Its note was committed when the phantom turn started; the entry that
    // goes back carries none.
    if let Some(msg) = cell.bound.take() {
        cell.written.push_front(Written { msg, note: None });
    }
}

/// A turn ended. `outcome` is `Some` when it was an auth failure. The caller
/// advances the session afterwards; while a hold exists `step` does not drain
/// the queue.
pub(super) fn on_turn_end(shared: &Shared, tag: &str, outcome: Option<TurnAuthOutcome>) {
    let link = &shared.login;
    let Some(outcome) = outcome else {
        // A turn that did not fail ends a resend: the message went through.
        let cleared = {
            let mut cell = lock_recover(&link.cell);
            // Only the bound frame is spent. Frames written after it are
            // still waiting for their own echoes, as are those written during
            // a turn the CLI began itself (a wake).
            let delivered = cell.bound.take();
            let resending = cell
                .hold
                .as_ref()
                .is_some_and(|h| h.phase == HoldPhase::Resending);
            // The turn went through: its pictures are only waiting for the
            // age and the cap to remove them.
            let mut files = delivered.as_ref().map(staged_files).unwrap_or_default();
            if resending {
                files.extend(
                    cell.hold
                        .take()
                        .and_then(|h| h.frame)
                        .map(|f| staged_files(&f))
                        .unwrap_or_default(),
                );
            }
            crate::ipc::act::image_staging::mark_delivered(&files);
            resending
        };
        if cleared {
            info!(tag, "held message resent: ok");
            shared.publish_queue(None);
            link.notify();
        }
        return;
    };

    let queued = lock_recover(&shared.pending).len();
    let (first, stamp_for) = {
        let mut cell = lock_recover(&link.cell);
        let bound = cell.bound.take();
        // An auth failure empties the line, as it did with one slot: the
        // notes of frames not yet bound are dropped uncommitted. The bound
        // frame's note was committed when its turn started, and stays so: the
        // held message is resent byte for byte, note included.
        cell.written.clear();
        match cell.hold.take() {
            Some(prev) if prev.phase == HoldPhase::Resending => {
                let hold = prev.failed_again(outcome.resendable);
                let id = hold.id.clone();
                cell.hold = Some(hold);
                (None, Some(id))
            }
            // A hold is already there and not being resent: another turn (not
            // ours) failed. Keep the hold as it is.
            Some(prev) => {
                cell.hold = Some(prev);
                (None, None)
            }
            None => {
                let hold = Hold::first(bound, outcome.resendable);
                let (resendable, id) = (hold.resendable, hold.id.clone());
                cell.hold = Some(hold);
                (Some(resendable), Some(id))
            }
        }
    };
    if let Some(id) = stamp_for {
        capture_stamp(link, id);
    }
    match first {
        Some(resendable) => {
            warn!(
                tag,
                signal = outcome.signal.id(),
                resendable,
                queued,
                "claude auth failure detected"
            );
        }
        None => info!(tag, "held message resent: auth_failed"),
    }
    shared.publish_queue(None);
    link.notify();
}

/// Note the credential as of this failure on the hold `hold_id`. The probe may
/// take seconds (a process), and the reader waits on nothing but stdout, so it
/// runs on a thread of its own; a probe that cannot say leaves the stamp to the
/// poller, which adopts the first one it sees.
fn capture_stamp(link: &Arc<LoginLink>, hold_id: String) {
    let Some(coordinator) = link.coordinator.clone() else {
        return;
    };
    let link = Arc::clone(link);
    let spawned = std::thread::Builder::new()
        .name("claude-login-stamp".into())
        .spawn(move || {
            if let CredentialStamp::Stamp(stamp) = coordinator.stamp_now() {
                let mut cell = lock_recover(&link.cell);
                if let Some(hold) = cell
                    .hold
                    .as_mut()
                    .filter(|h| h.id == hold_id && h.stamp_at_failure.is_none())
                {
                    hold.stamp_at_failure = Some(baseline_for(&stamp, hold.failed_at));
                }
            }
        });
    if let Err(e) = spawned {
        warn!("could not start the credential probe: {e}");
    }
}

// ── resending ──────────────────────────────────────────────────────────────────

/// What [`plan_resend`] decided, made under the session's locks.
enum ResendPlan {
    /// The hold is now `Resending` and the session `MidTurn`: write `frame`.
    Write {
        frame: Box<PendingMessage>,
        attempt: u8,
        prev_attempt_stamp: Option<String>,
    },
    /// Restart the session process first (the credential may be cached), then plan again.
    Escalate,
    Skip(ResendOutcome),
}

/// Decide whether `hold_id` may be written again and, if so, move the hold to
/// resending and the session to `MidTurn` in one step. `after_restart` skips the
/// trigger rules: the restart was already the escalation.
fn plan_resend(
    shared: &Shared,
    hold_id: &str,
    trigger: &ResendTrigger,
    after_restart: bool,
) -> ResendPlan {
    let mut state = lock_recover(&shared.state);
    let applying = lock_recover(&shared.model).applying.is_some();
    let mut cell = lock_recover(&shared.login.cell);
    let Some(hold) = cell.hold.as_mut() else {
        return ResendPlan::Skip(ResendOutcome::NoOp);
    };
    if hold.id != hold_id || hold.phase != HoldPhase::Held {
        return ResendPlan::Skip(ResendOutcome::NoOp);
    }
    let Some(frame) = hold.frame.clone() else {
        return ResendPlan::Skip(ResendOutcome::NoOp);
    };
    if !after_restart && !hold.allows(trigger) {
        return ResendPlan::Skip(ResendOutcome::NoOp);
    }
    if !after_restart && hold.escalation_due && matches!(trigger, ResendTrigger::Keychain { .. }) {
        hold.escalated = true;
        hold.escalation_due = false;
        return ResendPlan::Escalate;
    }
    if *state != SessionState::Idle || applying {
        return ResendPlan::Skip(ResendOutcome::Busy);
    }
    let prev_attempt_stamp = hold.last_attempt_stamp.clone();
    hold.phase = HoldPhase::Resending;
    hold.attempts = hold.attempts.saturating_add(1);
    if let ResendTrigger::Keychain { stamp } = trigger {
        hold.last_attempt_stamp = Some(stamp.clone());
    }
    *state = SessionState::MidTurn;
    ResendPlan::Write {
        frame: Box::new(frame),
        attempt: hold.attempts,
        prev_attempt_stamp,
    }
}

/// The message could not be written: back to waiting, as if nothing had been tried.
fn undo_resend(shared: &Shared, hold_id: &str, prev_attempt_stamp: Option<String>) {
    let mut state = lock_recover(&shared.state);
    let mut cell = lock_recover(&shared.login.cell);
    if let Some(hold) = cell.hold.as_mut().filter(|h| h.id == hold_id) {
        hold.phase = HoldPhase::Held;
        hold.attempts = hold.attempts.saturating_sub(1);
        hold.last_attempt_stamp = prev_attempt_stamp;
    }
    *state = SessionState::Idle;
}

// ── the manager's side ─────────────────────────────────────────────────────────

impl SessionManager {
    /// Give sessions spawned from now on a coordinator to tell of their holds
    /// (`LoginCoordinator::attach` calls this).
    pub fn configure_login(&mut self, coordinator: Arc<LoginCoordinator>) {
        self.login = Some(coordinator);
    }

    /// The coordinator, if one is configured.
    pub fn login(&self) -> Option<&Arc<LoginCoordinator>> {
        self.login.as_ref()
    }

    /// Is any session holding a message for a sign-in?
    pub fn has_login_hold(&self) -> bool {
        self.sessions
            .values()
            .any(|s| s.waits_for_login() && s.shared.login.paused())
    }

    /// Ask the coordinator to publish: something about a hold changed.
    pub(super) fn login_changed(&self) {
        if let Some(c) = &self.login {
            c.changed();
        }
    }

    /// Where `claude` is, for the sign-in instructions. Looking it up can run
    /// `which`, and this is called under the manager's lock on every publish, so
    /// a path found is kept (while it still runs) and one not found is not
    /// looked for again for a minute. An override in the environment is cheap
    /// and always read fresh.
    fn claude_bin(&self) -> Option<String> {
        const RETRY_AFTER: std::time::Duration = std::time::Duration::from_secs(60);
        if std::env::var(super::CLAUDE_BIN_ENV).is_ok_and(|p| !p.is_empty()) {
            return resolve_claude().ok().map(|p| p.display().to_string());
        }
        let mut cache = lock_recover(&self.claude_bin_cache);
        match &*cache {
            Some((Some(path), _)) if super::is_executable(path) => {
                return Some(path.display().to_string())
            }
            Some((None, at)) if at.elapsed() < RETRY_AFTER => return None,
            _ => {}
        }
        let found = resolve_claude().ok();
        *cache = Some((found.clone(), std::time::Instant::now()));
        found.map(|p| p.display().to_string())
    }

    /// Tell clients where things stand again, though nothing changed.
    fn rebroadcast_login(&self) {
        if let Some(c) = &self.login {
            c.rebroadcast();
        }
    }

    /// The whole picture: every session waiting for a sign-in.
    pub fn login_snapshot(&self) -> ServerMsg {
        let mut sessions: Vec<ClaudeLoginSession> = self
            .sessions
            .values()
            .filter(|s| s.stop_reason.is_none())
            .filter_map(|s| {
                let cell = lock_recover(&s.shared.login.cell);
                let hold = cell.hold.as_ref()?;
                Some(ClaudeLoginSession {
                    tag: s.tag.clone(),
                    hold_id: hold.frame.is_some().then(|| hold.id.clone()),
                    phase: hold.phase_on_wire(),
                    queued: lock_recover(&s.shared.pending).len() as u32,
                    failed_at: hold.failed_at.to_rfc3339_opts(SecondsFormat::Secs, true),
                    auto_resends_left: MAX_AUTO_RESENDS.saturating_sub(hold.attempts),
                })
            })
            .collect();
        sessions.sort_by(|a, b| a.tag.cmp(&b.tag));
        let needs_login = !sessions.is_empty();
        ServerMsg::ClaudeLoginState {
            needs_login,
            claude_bin: needs_login.then(|| self.claude_bin()).flatten(),
            watch: self
                .login
                .as_ref()
                .map_or(ClaudeLoginWatch::Keychain, |c| c.watch_state()),
            sessions,
        }
    }

    /// The watch saw `current`. Every hold that has not seen a stamp yet adopts
    /// it as the one the turn failed under; every hold whose credential has
    /// changed is resent (the one-attempt-per-stamp and other rules are
    /// `resend_held`'s), and a paused queue with nothing held is released.
    pub(crate) fn on_credential_stamp(&mut self, current: &str) {
        enum Act {
            Resend(String),
            Release,
        }
        let mut acts: Vec<(String, Act)> = Vec::new();
        for (tag, session) in self.sessions.iter().filter(|(_, s)| s.waits_for_login()) {
            let mut cell = lock_recover(&session.shared.login.cell);
            let Some(hold) = cell.hold.as_mut() else {
                continue;
            };
            let Some(base) = hold.stamp_at_failure.as_deref() else {
                hold.stamp_at_failure = Some(baseline_for(current, hold.failed_at));
                // Seen again (as a change, if the sign-in beat this look) on the next one.
                continue;
            };
            let changed = base != current;
            if changed && hold.noticed_stamp.as_deref() != Some(current) {
                hold.noticed_stamp = Some(current.to_owned());
                info!(tag, "claude credential changed");
            }
            if hold.frame.is_none() {
                if changed {
                    acts.push((tag.clone(), Act::Release));
                }
            } else if hold.resendable
                && hold.phase == HoldPhase::Held
                && (changed || hold.escalation_due)
            {
                acts.push((tag.clone(), Act::Resend(hold.id.clone())));
            }
        }
        for (tag, act) in acts {
            match act {
                Act::Resend(id) => {
                    self.resend_held(
                        &tag,
                        &id,
                        ResendTrigger::Keychain {
                            stamp: current.to_owned(),
                        },
                    );
                }
                Act::Release => {
                    self.drop_hold(&tag, None, false);
                }
            }
        }
    }

    /// Write `tag`'s held message again, exactly once. Under the session's locks
    /// the hold moves from held to resending only if `hold_id` is the current hold
    /// and it is waiting; anything else is a no-op that sends the current state
    /// again. See [`ResendTrigger`] for who may.
    ///
    /// A resend that fails again after the credential changed restarts the
    /// session process once (it may have cached the old credential) and resends
    /// once more after the respawn.
    pub fn resend_held(
        &mut self,
        tag: &str,
        hold_id: &str,
        trigger: ResendTrigger,
    ) -> ResendOutcome {
        self.resend_inner(tag, hold_id, &trigger, false)
    }

    fn resend_inner(
        &mut self,
        tag: &str,
        hold_id: &str,
        trigger: &ResendTrigger,
        after_restart: bool,
    ) -> ResendOutcome {
        let Some(session) = self.sessions.get(tag) else {
            return ResendOutcome::NoOp;
        };
        if !session.alive() {
            return ResendOutcome::NoOp;
        }
        let shared = session.shared.clone();
        match plan_resend(&shared, hold_id, trigger, after_restart) {
            ResendPlan::Skip(outcome) => {
                // A human's action that changed nothing still hears where things
                // stand; the poller's own tries stay quiet.
                if matches!(trigger, ResendTrigger::Manual) {
                    self.rebroadcast_login();
                }
                outcome
            }
            ResendPlan::Escalate => {
                info!(tag, "held message resent: restarting");
                if let Err(e) = self.restart(tag) {
                    // The hold stays with the downed session (see `restart`).
                    warn!(tag, "restart before resending a held message failed; the hold is kept and the respawn retried: {e:#}");
                    return ResendOutcome::Failed;
                }
                self.resend_inner(tag, hold_id, trigger, true)
            }
            ResendPlan::Write {
                frame,
                attempt,
                prev_attempt_stamp,
            } => {
                info!(
                    tag,
                    hold_id,
                    trigger = trigger.id(),
                    attempt,
                    "resending held message"
                );
                // The held message is being written again: the view stops showing it.
                shared.publish_queue(None);
                if write_recorded(&shared, &frame, None).is_ok() {
                    shared.broadcast(SessionEvent::State(SessionState::MidTurn));
                    shared.login.notify();
                    return ResendOutcome::Resent;
                }
                warn!(tag, "held message could not be written");
                undo_resend(&shared, hold_id, prev_attempt_stamp);
                shared.publish_queue(None);
                shared.broadcast(SessionEvent::State(SessionState::Idle));
                shared.login.notify();
                ResendOutcome::Busy
            }
        }
    }

    /// Drop `tag`'s hold, unpause its queue and let it drain. `hold_id` is the
    /// hold the human saw; `None` names a pause with nothing held. False (and
    /// nothing changes) when it is not the current one.
    pub fn discard_held(&mut self, tag: &str, hold_id: Option<&str>) -> bool {
        self.drop_hold(tag, hold_id, true)
    }

    fn drop_hold(&mut self, tag: &str, hold_id: Option<&str>, discarded: bool) -> bool {
        let Some(session) = self.sessions.get(tag) else {
            return false;
        };
        let shared = session.shared.clone();
        let (dropped, idle) = {
            let state = lock_recover(&shared.state);
            let mut cell = lock_recover(&shared.login.cell);
            let matches = match (&cell.hold, hold_id) {
                (Some(hold), Some(id)) => hold.frame.is_some() && hold.id == id,
                (Some(hold), None) => hold.frame.is_none(),
                (None, _) => false,
            };
            if matches {
                if let Some(frame) = cell.hold.as_ref().and_then(|h| h.frame.as_ref()) {
                    crate::ipc::act::image_staging::remove(&staged_files(frame));
                }
                cell.hold = None;
            }
            (matches, *state == SessionState::Idle)
        };
        if !dropped {
            self.rebroadcast_login();
            return false;
        }
        shared.publish_queue(None);
        if discarded {
            self.conversations.discard_candidate(&shared.ctx.session_id);
            info!(tag, "held message discarded");
        } else {
            info!(tag, "paused queue released after the credential changed");
        }
        // The queue drains now unless a turn is running (its end drains it).
        if idle {
            advance(&shared);
        }
        shared.login.notify();
        true
    }
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;

    /// A failure at 20:04:18 UTC with a sub-second part, as `Utc::now()` gives.
    fn failed_at() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 10, 18, 20, 4, 18).unwrap()
            + chrono::Duration::nanoseconds(600_000_000)
    }

    #[test]
    fn a_credential_written_seconds_after_the_failure_is_acted_on() {
        assert_eq!(
            baseline_for("20261018200420Z", failed_at()),
            BEFORE_ANY_STAMP
        );
    }

    #[test]
    fn a_credential_written_in_the_failure_second_is_adopted_as_the_one_it_failed_under() {
        // Documented limitation: the stamp has no finer grain than a second.
        assert_eq!(
            baseline_for("20261018200418Z", failed_at()),
            "20261018200418Z"
        );
    }

    #[test]
    fn a_credential_written_before_the_failure_is_adopted_as_is() {
        assert_eq!(
            baseline_for("20261018200000Z", failed_at()),
            "20261018200000Z"
        );
    }

    #[test]
    fn a_stamp_that_is_not_a_timestamp_is_adopted_as_is() {
        assert_eq!(baseline_for("not-a-time", failed_at()), "not-a-time");
        assert_eq!(baseline_for("", failed_at()), "");
    }
}
