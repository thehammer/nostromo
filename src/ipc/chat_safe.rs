//! What a transcript frame may carry to a phone: the one trimming both ends of
//! a routed `session_attach` apply.
//!
//! The satellite runs [`chat_safe`] on every transcript frame it answers a
//! routed attach with; the primary runs [`is_chat_safe`] on every one it
//! receives and drops a frame the function would change. So the primary never
//! trusts the satellite's trimming, and a satellite that forgot to trim is
//! refused rather than relayed.
//!
//! What a phone is shown (operator decision, PRD A7): user and assistant text,
//! and per tool call a summary line that expands to the tool input and
//! output. Everything free-form goes through the Mac's secret redactor
//! ([`Redactor`], the one used for followed-terminal and local-command
//! output) and is bounded, with a visible marker where it was cut. Paths are
//! kept as the Mac shows them.
//!
//! The function is idempotent: every cap lands at or under its limit and every
//! replacement text is a fixed string, so a second pass changes nothing.

use crate::ipc::protocol::ServerMsg;
use crate::ipc::stream_json::{AskOption, Turn, TurnBlock, TurnDelta, TurnOrigin};
use crate::terminal::redact::Redactor;

/// Turns a snapshot keeps (the newest).
pub const CHAT_MAX_TURNS: usize = 20;
/// The most a `session_turns` frame's JSON may be (8x under `MAX_FRAME_LEN`).
pub const CHAT_SNAPSHOT_BYTES: usize = 512 * 1024;
/// The most one turn's JSON may be before its oldest steps are folded away.
pub const CHAT_TURN_BYTES: usize = 256 * 1024;
/// A text block.
pub const TEXT_CAP: usize = 16 * 1024;
/// A user's input (and each part of a merged one).
pub const USER_INPUT_CAP: usize = 8 * 1024;
/// A tool call's collapsed summary line.
pub const SUMMARY_CAP: usize = 200;
/// A tool's name.
pub const TOOL_NAME_CAP: usize = 64;
/// A tool call's input JSON.
pub const TOOL_INPUT_CAP: usize = 16 * 1024;
/// A tool result's text.
pub const TOOL_OUTPUT_CAP: usize = 16 * 1024;
/// Error messages, a question, each option label and description, notes.
pub const SHORT_CAP: usize = 1024;
/// Options an `AskQuestion` keeps.
pub const MAX_OPTIONS: usize = 12;
/// Peer-message bodies and a local command's output.
pub const ORIGIN_TEXT_CAP: usize = 2 * 1024;

/// A string longer than this is cut before it is redacted, so one absurd tool
/// output does not cost the redactor its whole length. It is far above every
/// cap, and the cut backs up to a line end.
const PRE_TRIM: usize = 1024 * 1024;
/// The redactor is run again on its own output until it stops changing, at
/// most this many times in all.
const REDACT_PASSES: usize = 3;

/// Where a cut string says what was left out.
#[derive(Clone, Copy)]
enum Marker {
    /// `[truncated: the rest is on <host>]` after a newline.
    Rest,
    /// `[truncated, full output on <host>]` after a newline: a tool's input
    /// or output.
    Tool,
    /// A bare ellipsis, for a name or a one-line summary.
    Ellipsis,
}

impl Marker {
    fn text(self, host: &str) -> String {
        match self {
            Marker::Rest => format!("\n[truncated: the rest is on {host}]"),
            Marker::Tool => format!("\n[truncated, full output on {host}]"),
            Marker::Ellipsis => "…".to_owned(),
        }
    }
}

/// `msg` as a phone may be sent it. The identity for every variant except the
/// three transcript ones.
pub fn chat_safe(msg: ServerMsg, host: &str) -> ServerMsg {
    match msg {
        ServerMsg::SessionTurns {
            tag,
            turns,
            host: stamped,
        } => ServerMsg::SessionTurns {
            tag,
            turns: snapshot(turns, host, &stamped),
            host: stamped,
        },
        ServerMsg::SessionTurnDelta {
            tag,
            delta,
            host: stamped,
        } => ServerMsg::SessionTurnDelta {
            tag,
            delta: delta_safe(delta, host),
            host: stamped,
        },
        ServerMsg::SessionTurnOrigin {
            tag,
            turn_id,
            origin,
            host: stamped,
        } => ServerMsg::SessionTurnOrigin {
            tag,
            turn_id,
            origin: origin_safe(origin, host),
            host: stamped,
        },
        other => other,
    }
}

/// Would [`chat_safe`] leave `msg` as it is?
pub fn is_chat_safe(msg: &ServerMsg, host: &str) -> bool {
    match (
        serde_json::to_value(chat_safe(msg.clone(), host)),
        serde_json::to_value(msg),
    ) {
        (Ok(after), Ok(before)) => after == before,
        _ => false,
    }
}

// ── redaction and caps ────────────────────────────────────────────────────────

/// Redact secrets, run again until the output stops changing (a
/// `[redacted: …]` marker re-matching would otherwise make a second pass
/// differ), at most [`REDACT_PASSES`] runs.
fn redact(text: &str) -> String {
    let text = pre_trim(text);
    let mut current = Redactor::new().redact(text).0;
    for _ in 1..REDACT_PASSES {
        let next = Redactor::new().redact(&current).0;
        if next == current {
            break;
        }
        current = next;
    }
    current
}

/// `text`, cut to [`PRE_TRIM`] at a line end when it is longer.
fn pre_trim(text: &str) -> &str {
    if text.len() <= PRE_TRIM {
        return text;
    }
    let mut end = PRE_TRIM;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    match text[..end].rfind('\n') {
        Some(line_end) => &text[..line_end],
        None => &text[..end],
    }
}

/// `text` within `cap` bytes, ending in the marker when it was cut. A string
/// within the cap is returned as it is.
fn cap(text: String, cap: usize, marker: Marker, host: &str) -> String {
    if text.len() <= cap {
        return text;
    }
    let marker = marker.text(host);
    let keep = cap.saturating_sub(marker.len());
    let mut end = keep;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = String::with_capacity(end + marker.len());
    out.push_str(&text[..end]);
    out.push_str(&marker);
    out.truncate(cap);
    out
}

/// Redact, then cap.
fn tidy(text: String, limit: usize, marker: Marker, host: &str) -> String {
    cap(redact(&text), limit, marker, host)
}

/// [`tidy`], and whether the text was cut.
fn tidy_flagged(text: String, limit: usize, marker: Marker, host: &str) -> (String, bool) {
    let redacted = redact(&text);
    let cut = redacted.len() > limit;
    (cap(redacted, limit, marker, host), cut)
}

fn short(text: String, host: &str) -> String {
    tidy(text, SHORT_CAP, Marker::Rest, host)
}

// ── blocks and turns ──────────────────────────────────────────────────────────

fn block_safe(block: TurnBlock, host: &str) -> TurnBlock {
    match block {
        TurnBlock::Text {
            text,
            parent_tool_use_id,
        } => TurnBlock::Text {
            text: tidy(text, TEXT_CAP, Marker::Rest, host),
            parent_tool_use_id,
        },
        TurnBlock::ToolCall {
            tool_name,
            input_summary,
            input_full,
            tool_use_id,
            target,
            ts,
            parent_tool_use_id,
        } => TurnBlock::ToolCall {
            tool_name: cap(tool_name, TOOL_NAME_CAP, Marker::Ellipsis, host),
            input_summary: tidy(input_summary, SUMMARY_CAP, Marker::Ellipsis, host),
            input_full: tidy(input_full, TOOL_INPUT_CAP, Marker::Tool, host),
            tool_use_id,
            target,
            ts,
            parent_tool_use_id,
        },
        TurnBlock::ToolResult {
            content,
            is_error,
            tool_use_id,
            ts,
            parent_tool_use_id,
        } => TurnBlock::ToolResult {
            content: tidy(content, TOOL_OUTPUT_CAP, Marker::Tool, host),
            is_error,
            tool_use_id,
            ts,
            parent_tool_use_id,
        },
        TurnBlock::ErrorMessage { message } => TurnBlock::ErrorMessage {
            message: short(message, host),
        },
        TurnBlock::AskQuestion {
            question,
            header,
            options,
            multi_select,
            tool_use_id,
        } => TurnBlock::AskQuestion {
            question: short(question, host),
            header: short(header, host),
            options: options
                .into_iter()
                .take(MAX_OPTIONS)
                .map(|o| AskOption {
                    label: short(o.label, host),
                    description: short(o.description, host),
                    recommended: o.recommended,
                })
                .collect(),
            multi_select,
            tool_use_id,
        },
        TurnBlock::Note {
            note_kind,
            text,
            ts,
        } => TurnBlock::Note {
            note_kind,
            text: short(text, host),
            ts,
        },
        summary @ TurnBlock::ResultSummary { .. } => summary,
    }
}

fn origin_safe(origin: TurnOrigin, host: &str) -> TurnOrigin {
    match origin {
        TurnOrigin::InjectedContext {
            kind,
            title,
            text: _,
            truncated,
        } => TurnOrigin::InjectedContext {
            kind,
            title: short(title, host),
            text: String::new(),
            truncated,
        },
        TurnOrigin::PeerMessage { items, omitted } => TurnOrigin::PeerMessage {
            items: items
                .into_iter()
                .map(|mut item| {
                    let (body, cut) =
                        tidy_flagged(item.body, ORIGIN_TEXT_CAP, Marker::Rest, host);
                    item.body = body;
                    item.truncated |= cut;
                    item
                })
                .collect(),
            omitted,
        },
        TurnOrigin::LocalCommand {
            command,
            args,
            output,
            stream,
            truncated,
            compact,
        } => {
            let (output, cut) = tidy_flagged(output, ORIGIN_TEXT_CAP, Marker::Rest, host);
            TurnOrigin::LocalCommand {
                command: short(command, host),
                args: short(args, host),
                output,
                stream,
                truncated: truncated || cut,
                compact: compact.map(|mut c| {
                    c.error = c.error.map(|e| short(e, host));
                    c
                }),
            }
        }
        TurnOrigin::TaskWake { items, omitted } => TurnOrigin::TaskWake {
            items: items
                .into_iter()
                .map(|mut item| {
                    item.description = short(item.description, host);
                    item
                })
                .collect(),
            omitted,
        },
        TurnOrigin::MotherJobNotice { items } => TurnOrigin::MotherJobNotice {
            items: items
                .into_iter()
                .map(|mut item| {
                    item.title = short(item.title, host);
                    item
                })
                .collect(),
        },
        // Metadata only (ids, counts, fixed words).
        other @ (TurnOrigin::TerminalDelivery { .. }
        | TurnOrigin::TerminalFollowNotice { .. }
        | TurnOrigin::Unknown) => other,
    }
}

/// One turn with every free-form field redacted and capped. Its total size is
/// bounded by [`fit_turn`], which [`snapshot`] and [`delta_safe`] run after.
fn turn_safe(turn: Turn, host: &str) -> Turn {
    let Turn {
        id,
        user_input,
        timestamp,
        blocks,
        is_complete,
        origin,
        user_parts,
    } = turn;
    Turn {
        id,
        user_input: tidy(user_input, USER_INPUT_CAP, Marker::Rest, host),
        timestamp,
        blocks: blocks.into_iter().map(|b| block_safe(b, host)).collect(),
        is_complete,
        origin: origin.map(|o| origin_safe(o, host)),
        user_parts: user_parts
            .into_iter()
            .map(|p| tidy(p, USER_INPUT_CAP, Marker::Rest, host))
            .collect(),
    }
}

// ── sizes ─────────────────────────────────────────────────────────────────────

/// Counts the bytes of a serialisation without keeping them.
#[derive(Default)]
struct Counter(usize);

impl std::io::Write for Counter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0 += buf.len();
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// The JSON size of `value` in bytes (`usize::MAX` if it cannot be
/// serialised, so it never counts as fitting).
fn json_len<T: serde::Serialize>(value: &T) -> usize {
    let mut counter = Counter::default();
    match serde_json::to_writer(&mut counter, value) {
        Ok(()) => counter.0,
        Err(_) => usize::MAX,
    }
}

/// Make one turn's JSON fit [`CHAT_TURN_BYTES`].
///
/// First the oldest tool results' text (and their calls' input) is replaced by
/// a fixed pointer to the host, oldest first, until the turn fits. If it still
/// does not, only its newest blocks within the budget are kept, behind a
/// leading note of how many earlier steps stay on the host.
fn fit_turn(mut turn: Turn, host: &str) -> Turn {
    let mut total = json_len(&turn);
    if total <= CHAT_TURN_BYTES {
        return turn;
    }
    let output_note = format!("[output on {host}]");
    let input_note = format!("[input on {host}]");
    for i in 0..turn.blocks.len() {
        if total <= CHAT_TURN_BYTES {
            break;
        }
        let before = json_len(&turn.blocks[i]);
        match &mut turn.blocks[i] {
            TurnBlock::ToolResult { content, .. } => content.clone_from(&output_note),
            TurnBlock::ToolCall { input_full, .. } => input_full.clone_from(&input_note),
            _ => continue,
        }
        total = total - before + json_len(&turn.blocks[i]);
    }
    if total <= CHAT_TURN_BYTES {
        return turn;
    }
    // Still too big: the newest blocks that fit, behind a note.
    let lens: Vec<usize> = turn.blocks.iter().map(json_len).collect();
    let skeleton = {
        let mut bare = turn.clone();
        bare.blocks.clear();
        json_len(&bare)
    };
    // The note's own size, with room for a five-digit count.
    let note_room = json_len(&TurnBlock::text(format!(
        "[{} earlier steps are on {host}]",
        99_999
    ))) + 1;
    let budget = CHAT_TURN_BYTES.saturating_sub(skeleton + note_room);
    let mut used = 0usize;
    let mut first_kept = turn.blocks.len();
    for (i, len) in lens.iter().enumerate().rev() {
        if used + len + 1 > budget {
            break;
        }
        used += len + 1;
        first_kept = i;
    }
    let dropped = first_kept;
    let mut blocks = Vec::with_capacity(turn.blocks.len() - dropped + 1);
    blocks.push(TurnBlock::text(format!(
        "[{dropped} earlier steps are on {host}]"
    )));
    blocks.extend(turn.blocks.drain(first_kept..));
    turn.blocks = blocks;
    turn
}

/// The snapshot: per-turn trimming, the newest [`CHAT_MAX_TURNS`], and the
/// oldest turns dropped until the whole frame fits [`CHAT_SNAPSHOT_BYTES`].
fn snapshot(mut turns: Vec<Turn>, host: &str, stamped: &Option<String>) -> Vec<Turn> {
    if turns.len() > CHAT_MAX_TURNS {
        turns.drain(..turns.len() - CHAT_MAX_TURNS);
    }
    let turns: Vec<Turn> = turns
        .into_iter()
        .map(|t| fit_turn(turn_safe(t, host), host))
        .collect();
    // What the frame costs besides its turns (the tag is a client's own, so
    // leave room for the longest the daemon accepts).
    let base = json_len(&ServerMsg::SessionTurns {
        tag: "x".repeat(256),
        turns: Vec::new(),
        host: stamped.clone().or_else(|| Some(host.to_owned())),
    });
    let lens: Vec<usize> = turns.iter().map(json_len).collect();
    let mut total = base + lens.iter().sum::<usize>() + lens.len().saturating_sub(1);
    let mut skip = 0;
    while total > CHAT_SNAPSHOT_BYTES && skip < turns.len() {
        total -= lens[skip] + 1;
        skip += 1;
    }
    turns.into_iter().skip(skip).collect()
}

fn delta_safe(delta: TurnDelta, host: &str) -> TurnDelta {
    match delta {
        TurnDelta::TurnStarted { turn } => TurnDelta::TurnStarted {
            turn: fit_turn(turn_safe(turn, host), host),
        },
        TurnDelta::BlockAppended { turn_id, block } => TurnDelta::BlockAppended {
            turn_id,
            block: block_safe(block, host),
        },
        TurnDelta::TurnErrored {
            turn_id,
            message,
            discarded,
        } => TurnDelta::TurnErrored {
            turn_id,
            message: short(message, host),
            discarded,
        },
        TurnDelta::Note { turn_id, block } => TurnDelta::Note {
            turn_id,
            block: block_safe(block, host),
        },
        completed @ TurnDelta::TurnCompleted { .. } => completed,
    }
}
