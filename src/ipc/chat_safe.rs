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
//!
//! [`for_device`] is the one entry point for what a paired device is sent:
//! the satellite's reply to a routed attach runs it, and so does the primary's
//! network filter for a paired device (`peer::outbound(Paired)`) on every
//! frame, its own sessions' and a satellite's alike. A frame a satellite
//! already trimmed passes it unchanged.

use crate::ipc::protocol::{QuestionState, ServerMsg};
use crate::ipc::stream_json::{AskOption, SentFrom, Turn, TurnBlock, TurnDelta, TurnOrigin};
use crate::ipc::visual_wire::VisualOffer;
use crate::model::notes::NoteKind;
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

/// Items an origin (peer messages, task wakes, job notices) and a turn's
/// `user_parts` keep.
pub const MAX_ITEMS: usize = 20;
/// A sender's name, socket or mode, and an injected context's kind.
pub const NAME_CAP: usize = 128;
/// The most passes [`tidy`] makes before giving up on a text.
const TIDY_PASSES: usize = 6;
/// Stands in for a text the redactor and the cap cannot settle on.
const UNSTABLE_TEXT: &str = "[redacted: unstable-text]";

/// A string longer than this is cut before it is redacted, so one absurd tool
/// output does not cost the redactor its whole length. It is far above every
/// cap, and the cut backs up to a line end.
const PRE_TRIM: usize = 1024 * 1024;
/// Hide an existing `[redacted: …]` marker while the redactor runs (private-use
/// characters, which no text means anything by).
const STAND_IN_OPEN: char = '\u{E000}';
const STAND_IN_CLOSE: char = '\u{E001}';
/// The most redaction passes (see [`redact`]).
const REDACT_PASSES: usize = 4;
/// How a redaction marker begins.
const MARKER_OPEN: &str = "[redacted: ";
/// Every marker `terminal::redact::Redactor` writes, spelled out (a kind per
/// `RedactionKind`, and the private-key block that never ended). Only these
/// exact strings are ever hidden from the redactor (see [`lift_markers`]); the
/// test `every_marker_the_redactor_writes_is_known` fails if the redactor
/// grows another.
const KNOWN_MARKERS: [&str; 11] = [
    "[redacted: aws-access-key]",
    "[redacted: aws-secret-key]",
    "[redacted: bearer-token]",
    "[redacted: api-token]",
    "[redacted: secret-assignment]",
    "[redacted: url-password]",
    "[redacted: private-key]",
    "[redacted: basic-auth]",
    "[redacted: ssn]",
    "[redacted: dob]",
    "[redacted: private-key (no END line; output resumes)]",
];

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

/// The longest target a stall card names.
pub const STALL_TARGET_CAP: usize = 120;
/// The longest option label or device name a question's state carries.
pub const QUESTION_TEXT_CAP: usize = 200;

/// `msg` as a phone may be sent it. The identity for every variant except the
/// three transcript ones and the three attach frames of the Act tier
/// (`tool`, `target`, `by` and `choice` are short, redacted and capped).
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
        ServerMsg::SessionApprovalStall {
            tag,
            host: stamped,
            stall_id,
            tool,
            target,
            state,
        } => ServerMsg::SessionApprovalStall {
            tag,
            host: stamped,
            stall_id,
            tool: name(tool, TOOL_NAME_CAP, host),
            target: name(target, STALL_TARGET_CAP, host),
            state,
        },
        ServerMsg::SessionQuestionState {
            tag,
            host: stamped,
            tool_use_id,
            turn_id,
            block_index,
            state,
        } => ServerMsg::SessionQuestionState {
            tag,
            host: stamped,
            tool_use_id,
            turn_id,
            block_index,
            state: match state {
                QuestionState::Answered { by, choice } => QuestionState::Answered {
                    by: name(by, DEVICE_NAME_CAP, host),
                    choice: choice.map(|c| name(c, QUESTION_TEXT_CAP, host)),
                },
                other => other,
            },
        },
        other => other,
    }
}

/// This daemon's own host label: what the markers of a frame it never stamped
/// (one of its own sessions') name. Set once at start; `local_host_label`'s
/// answer until then.
static LOCAL_HOST: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// Name this daemon's own host for [`for_device`]'s markers. The first call wins.
pub fn set_local_host(name: String) {
    let _ = LOCAL_HOST.set(name);
}

/// The host [`for_device`] names in the markers of an unstamped frame.
pub fn local_host() -> &'static str {
    LOCAL_HOST.get_or_init(|| crate::push::local_host_label(None))
}

/// `msg` as a paired device may be sent it: [`chat_safe`], with the markers
/// naming the host the frame is stamped with, else this daemon (its own
/// session). The identity for every frame that carries no conversation text.
pub fn for_device(msg: ServerMsg) -> ServerMsg {
    let stamped = match &msg {
        ServerMsg::SessionTurns { host, .. }
        | ServerMsg::SessionTurnDelta { host, .. }
        | ServerMsg::SessionTurnOrigin { host, .. }
        | ServerMsg::SessionApprovalStall { host, .. }
        | ServerMsg::SessionQuestionState { host, .. } => host.clone(),
        _ => return msg,
    };
    let host = stamped.unwrap_or_else(|| local_host().to_string());
    chat_safe(msg, &host)
}

/// A short free-form field (a device's name, an option label) as a phone may
/// be sent it: redacted and capped at `limit` bytes, ending in `…` when cut.
pub fn redacted_name(text: String, limit: usize, host: &str) -> String {
    name(text, limit, host)
}

/// `text` after the Mac's secret redactor, to a fixed point (a second call
/// changes nothing). The card builder and the card check use it.
pub fn redact_text(text: &str) -> String {
    redact(text)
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

/// Redact secrets, to a fixed point.
///
/// The redactor is not idempotent on its own output: given
/// `Bearer [redacted: bearer-token]` or `password=[redacted: secret-assignment]`
/// it takes the marker for the value and replaces it again, with another
/// marker or a nested one. So every pass after the first hides the existing
/// markers behind stand-ins while the redactor runs, and the pass is repeated
/// until its output stops changing (a marker may change kind once, never
/// again). The result is a fixed point, so a second `redact` over it changes
/// nothing: the primary re-runs this to check the satellite's work.
fn redact(text: &str) -> String {
    let mut current = pre_trim(text).replace([STAND_IN_OPEN, STAND_IN_CLOSE], "");
    for _ in 0..REDACT_PASSES {
        let next = redact_once(&current);
        if next == current {
            break;
        }
        current = next;
    }
    current
}

/// One run of the redactor over `text` with its markers hidden.
fn redact_once(text: &str) -> String {
    let (lifted, markers) = lift_markers(text);
    let redacted = Redactor::new().redact(&lifted).0;
    put_markers_back(&redacted, &markers)
}

/// `text` with each marker the redactor itself writes (exactly, see
/// [`KNOWN_MARKERS`]) replaced by a numbered stand-in, and the markers in
/// order. Marker-shaped text that is not exactly one of them is left for the
/// redactor to read, so a secret cannot be hidden inside a made-up marker.
fn lift_markers(text: &str) -> (String, Vec<&'static str>) {
    let mut out = String::with_capacity(text.len());
    let mut markers = Vec::new();
    let mut rest = text;
    let mut from = 0;
    while let Some(found) = rest[from..].find(MARKER_OPEN) {
        let at = from + found;
        match KNOWN_MARKERS.iter().find(|m| rest[at..].starts_with(**m)) {
            Some(marker) => {
                out.push_str(&rest[..at]);
                out.push(STAND_IN_OPEN);
                out.push_str(&markers.len().to_string());
                out.push(STAND_IN_CLOSE);
                markers.push(*marker);
                rest = &rest[at + marker.len()..];
                from = 0;
            }
            None => from = at + MARKER_OPEN.len(),
        }
    }
    out.push_str(rest);
    (out, markers)
}

/// Undo [`lift_markers`]. A stand-in the redactor consumed is already a fresh
/// marker in the text.
fn put_markers_back(text: &str, markers: &[&'static str]) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find(STAND_IN_OPEN) {
        out.push_str(&rest[..open]);
        let after = &rest[open + STAND_IN_OPEN.len_utf8()..];
        let restored = after.find(STAND_IN_CLOSE).and_then(|close| {
            let marker = after[..close]
                .parse::<usize>()
                .ok()
                .and_then(|n| markers.get(n))?;
            Some((*marker, close + STAND_IN_CLOSE.len_utf8()))
        });
        match restored {
            Some((marker, used)) => {
                out.push_str(marker);
                rest = &after[used..];
            }
            // Damaged by the redactor: not a stand-in any more.
            None => rest = after,
        }
    }
    out.push_str(rest);
    out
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

/// Redact, then cap, repeated until nothing changes. The cut can make text the
/// redactor matches (`AKIA` + 40 capitals is no key; cut to `AKIA` + 16 letters
/// and the marker it is), so one pass is not a fixed point and the primary's
/// [`is_chat_safe`] check would drop the frame. If the text does not settle
/// within [`TIDY_PASSES`] it becomes [`UNSTABLE_TEXT`], a fixed point that fits
/// every cap.
fn tidy(text: String, limit: usize, marker: Marker, host: &str) -> String {
    let mut current = text;
    for _ in 0..TIDY_PASSES {
        let next = cap(redact(&current), limit, marker, host);
        if next == current {
            return next;
        }
        current = next;
    }
    UNSTABLE_TEXT.to_owned()
}

/// [`tidy`], and whether the text was cut.
fn tidy_flagged(text: String, limit: usize, marker: Marker, host: &str) -> (String, bool) {
    let cut = redact(&text).len() > limit;
    (tidy(text, limit, marker, host), cut)
}

/// Cap a list at `limit` items; the second value is how many were left out.
fn cap_items<T>(items: Vec<T>, limit: usize) -> (Vec<T>, usize) {
    let left_out = items.len().saturating_sub(limit);
    (items.into_iter().take(limit).collect(), left_out)
}

fn name(text: String, limit: usize, host: &str) -> String {
    tidy(text, limit, Marker::Ellipsis, host)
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
            target: _,
            ts,
            parent_tool_use_id,
        } if crate::visuals::is_show_picture_tool(&tool_name) => {
            let (input_summary, input_full) = picture_call_safe(&input_summary, &input_full, host);
            TurnBlock::ToolCall {
                tool_name,
                input_summary,
                input_full,
                tool_use_id,
                // The picture's path is never a target.
                target: None,
                ts,
                parent_tool_use_id,
            }
        }
        TurnBlock::ToolCall {
            tool_name,
            input_summary,
            input_full,
            tool_use_id,
            target,
            ts,
            parent_tool_use_id,
        } => TurnBlock::ToolCall {
            tool_name: tidy(tool_name, TOOL_NAME_CAP, Marker::Ellipsis, host),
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
            visual,
        } => TurnBlock::Note {
            note_kind,
            text: short(text, host),
            ts,
            visual: visual.and_then(visual_safe),
        },
        summary @ TurnBlock::ResultSummary { .. } => summary,
    }
}

/// A picture call's input as a transcript may carry it (C6), again on the
/// primary's check: only `title`, `description` and `view_id`, never a path.
/// An input that is not JSON, or that the redactor broke, is the fixed
/// `[input on <host>]` (what `fit_turn` writes too), so a second pass changes
/// nothing.
fn picture_call_safe(input_summary: &str, input_full: &str, host: &str) -> (String, String) {
    let input_note = format!("[input on {host}]");
    let stripped = serde_json::from_str::<serde_json::Value>(input_full).map_or_else(
        |_| input_note.clone(),
        |v| crate::ipc::stream_json::pretty_json(&crate::visuals::call_input_without_path(&v)),
    );
    let full = tidy(stripped, TOOL_INPUT_CAP, Marker::Tool, host);
    match serde_json::from_str::<serde_json::Value>(&full) {
        Ok(v) => {
            let summary = tidy(
                crate::visuals::call_summary(&v),
                SUMMARY_CAP,
                Marker::Ellipsis,
                host,
            );
            (summary, full)
        }
        Err(_) => (
            tidy(
                input_summary.to_owned(),
                SUMMARY_CAP,
                Marker::Ellipsis,
                host,
            ),
            input_note,
        ),
    }
}

/// [`tidy`] for a field capped in characters (a title, a description): the
/// redactor to a fixed point, then at most `limit` characters, no marker.
fn tidy_chars(text: &str, limit: usize) -> String {
    let mut current = text.to_owned();
    for _ in 0..TIDY_PASSES {
        let cut: String = redact(&current).chars().take(limit).collect();
        let next = cut.trim().to_owned();
        if next == current {
            return next;
        }
        current = next;
    }
    UNSTABLE_TEXT.to_owned()
}

/// A visual offer as a phone may be sent it (W2), or `None` when it is out of
/// contract, so the note is a plain note.
fn visual_safe(mut offer: VisualOffer) -> Option<VisualOffer> {
    if !offer.in_contract() {
        return None;
    }
    offer.title = offer
        .title
        .map(|t| {
            let flat: String = t
                .chars()
                .filter_map(|c| match c {
                    '\n' | '\r' | '\t' => Some(' '),
                    c if c.is_control() => None,
                    c => Some(c),
                })
                .collect();
            tidy_chars(&flat, crate::visuals::MAX_TITLE_CHARS)
        })
        .filter(|t| !t.is_empty());
    let description: String = offer
        .description
        .replace("\r\n", "\n")
        .chars()
        .filter(|c| *c == '\n' || !c.is_control())
        .collect();
    offer.description = tidy_chars(&description, crate::visuals::MAX_DESCRIPTION_CHARS);
    (!offer.description.is_empty()).then_some(offer)
}

/// At most [`crate::visuals::MAX_PER_TURN`] visual offers per turn: the first
/// ones stay, later ones are removed. A live `BlockAppended` has no turn to
/// count in; the Mac's own cap per turn bounds that path.
fn cap_visuals(blocks: Vec<TurnBlock>) -> Vec<TurnBlock> {
    let mut seen = 0usize;
    blocks
        .into_iter()
        .filter(|b| match b {
            TurnBlock::Note {
                note_kind: NoteKind::Visual,
                visual: Some(_),
                ..
            } => {
                seen += 1;
                seen <= crate::visuals::MAX_PER_TURN
            }
            _ => true,
        })
        .collect()
}

fn origin_safe(origin: TurnOrigin, host: &str) -> TurnOrigin {
    match origin {
        TurnOrigin::InjectedContext {
            kind,
            title,
            text: _,
            truncated,
        } => TurnOrigin::InjectedContext {
            kind: name(kind, NAME_CAP, host),
            title: short(title, host),
            text: String::new(),
            truncated,
        },
        TurnOrigin::PeerMessage { items, omitted } => {
            let (items, left_out) = cap_items(items, MAX_ITEMS);
            TurnOrigin::PeerMessage {
                items: items
                    .into_iter()
                    .map(|mut item| {
                        let (body, cut) =
                            tidy_flagged(item.body, ORIGIN_TEXT_CAP, Marker::Rest, host);
                        item.body = body;
                        item.truncated |= cut;
                        item.from_name = item.from_name.map(|s| name(s, NAME_CAP, host));
                        item.from_mode = item.from_mode.map(|s| name(s, NAME_CAP, host));
                        item.from_socket = item.from_socket.map(|s| name(s, NAME_CAP, host));
                        item
                    })
                    .collect(),
                omitted: omitted.saturating_add(left_out as u32),
            }
        }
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
        TurnOrigin::TaskWake { items, omitted } => {
            let (items, left_out) = cap_items(items, MAX_ITEMS);
            TurnOrigin::TaskWake {
                items: items
                    .into_iter()
                    .map(|mut item| {
                        item.description = short(item.description, host);
                        item
                    })
                    .collect(),
                omitted: omitted.saturating_add(left_out as u32),
            }
        }
        TurnOrigin::MotherJobNotice { items } => TurnOrigin::MotherJobNotice {
            items: cap_items(items, MAX_ITEMS)
                .0
                .into_iter()
                .map(|mut item| {
                    item.title = short(item.title, host);
                    item.reason = item.reason.map(|r| short(r, host));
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
        sent_from,
        image_count,
    } = turn;
    Turn {
        id,
        user_input: tidy(user_input, USER_INPUT_CAP, Marker::Rest, host),
        timestamp,
        blocks: cap_visuals(blocks.into_iter().map(|b| block_safe(b, host)).collect()),
        is_complete,
        origin: origin.map(|o| origin_safe(o, host)),
        user_parts: user_parts_safe(user_parts, host),
        // The operator's own device name: kept, tidied and capped.
        sent_from: sent_from.map(|f| SentFrom {
            device_name: name(f.device_name, DEVICE_NAME_CAP, host),
            device_kind: f.device_kind,
        }),
        image_count,
    }
}

/// The longest device name a turn's `sent_from` carries.
pub const DEVICE_NAME_CAP: usize = 64;

/// At most [`MAX_ITEMS`] parts: past that, the first `MAX_ITEMS - 1` and a last
/// part `[n more]` (so a second pass finds exactly `MAX_ITEMS` and leaves it).
fn user_parts_safe(parts: Vec<String>, host: &str) -> Vec<String> {
    let total = parts.len();
    let keep = if total > MAX_ITEMS {
        MAX_ITEMS - 1
    } else {
        total
    };
    let mut out: Vec<String> = parts
        .into_iter()
        .take(keep)
        .map(|p| tidy(p, USER_INPUT_CAP, Marker::Rest, host))
        .collect();
    if total > keep {
        out.push(format!("[{} more]", total - keep));
    }
    out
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipc::stream_json::{PeerMessageItem, TaskWakeItem};

    const HOST: &str = "studio";
    const GH: &str = "ghp_a1B2c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8";
    const AWS: &str = "AKIAQ3EGRKDZW4XVNP5T";

    fn turn(id: &str, input: &str, blocks: Vec<TurnBlock>) -> Turn {
        Turn {
            id: id.into(),
            user_input: input.into(),
            timestamp: None,
            blocks,
            is_complete: true,
            origin: None,
            user_parts: Vec::new(),
            sent_from: None,
            image_count: 0,
        }
    }

    #[test]
    fn a_device_label_is_kept_tidied_and_capped_at_64() {
        let labelled = |name: &str| {
            let mut t = turn("t1", "hi", vec![]);
            t.sent_from = Some(SentFrom {
                device_name: name.into(),
                device_kind: crate::ipc::devices::DeviceKind::Iphone,
            });
            turns_msg(vec![t])
        };
        let name_of = |m: ServerMsg| match m {
            ServerMsg::SessionTurns { turns, .. } => {
                turns[0].sent_from.clone().unwrap().device_name
            }
            other => panic!("{other:?}"),
        };
        let safe = chat_safe(labelled("Ada's iPhone"), HOST);
        assert!(is_chat_safe(&safe, HOST));
        assert_eq!(name_of(safe), "Ada's iPhone");
        let long = chat_safe(labelled(&"x".repeat(200)), HOST);
        assert!(is_chat_safe(&long, HOST));
        let long = name_of(long);
        assert!(
            long.len() <= DEVICE_NAME_CAP && long.starts_with("xxxx"),
            "{long}"
        );
        let secret = name_of(chat_safe(labelled(GH), HOST));
        assert!(!secret.contains(GH), "{secret}");
    }

    fn call(name: &str, summary: &str, full: &str) -> TurnBlock {
        TurnBlock::ToolCall {
            tool_name: name.into(),
            input_summary: summary.into(),
            input_full: full.into(),
            tool_use_id: Some("toolu_1".into()),
            target: None,
            ts: None,
            parent_tool_use_id: None,
        }
    }

    fn result(content: &str, is_error: bool) -> TurnBlock {
        TurnBlock::ToolResult {
            content: content.into(),
            is_error,
            tool_use_id: Some("toolu_1".into()),
            ts: None,
            parent_tool_use_id: None,
        }
    }

    fn turns_msg(turns: Vec<Turn>) -> ServerMsg {
        ServerMsg::SessionTurns {
            tag: "cody-1".into(),
            turns,
            host: None,
        }
    }

    fn safe_turns(msg: ServerMsg) -> Vec<Turn> {
        match chat_safe(msg, HOST) {
            ServerMsg::SessionTurns { turns, .. } => turns,
            other => panic!("{other:?}"),
        }
    }

    fn one_block(block: TurnBlock) -> TurnBlock {
        let mut turns = safe_turns(turns_msg(vec![turn("t0", "hi", vec![block])]));
        turns.remove(0).blocks.remove(0)
    }

    fn json(msg: &ServerMsg) -> String {
        serde_json::to_string(msg).unwrap()
    }

    #[test]
    fn a_frame_that_is_not_a_transcript_passes_unchanged() {
        let msg = ServerMsg::SessionState {
            tag: "cody-1".into(),
            state: crate::ipc::stream_json::SessionState::Idle,
            host: None,
        };
        assert_eq!(json(&chat_safe(msg.clone(), HOST)), json(&msg));
    }

    #[test]
    fn text_is_redacted_and_capped_with_a_marker() {
        let TurnBlock::Text { text, .. } = one_block(TurnBlock::text(format!("token {GH} ok")))
        else {
            panic!()
        };
        assert!(!text.contains(GH), "{text}");
        assert!(text.contains("ok"));

        let TurnBlock::Text { text, .. } = one_block(TurnBlock::text("x".repeat(TEXT_CAP * 2)))
        else {
            panic!()
        };
        assert!(text.len() <= TEXT_CAP, "{}", text.len());
        assert!(
            text.ends_with("[truncated: the rest is on studio]"),
            "{text}"
        );
    }

    #[test]
    fn user_input_is_redacted_and_capped() {
        let turns = safe_turns(turns_msg(vec![turn(
            "t0",
            &format!("{GH} {}", "y".repeat(USER_INPUT_CAP * 2)),
            vec![],
        )]));
        assert!(!turns[0].user_input.contains(GH));
        assert!(turns[0].user_input.len() <= USER_INPUT_CAP);
        assert!(turns[0].user_input.ends_with("on studio]"));
    }

    #[test]
    fn a_tool_calls_input_is_redacted_and_capped_and_its_target_kept() {
        let block = TurnBlock::ToolCall {
            tool_name: "Bash".into(),
            input_summary: "deploy --password hunter2".into(),
            input_full: format!(
                "{{\"command\": \"deploy --password hunter2\", \"pad\": \"{}\"}}",
                "z".repeat(TOOL_INPUT_CAP * 2)
            ),
            tool_use_id: Some("toolu_1".into()),
            target: Some("/Users/x/code/blog/src/a.rs".into()),
            ts: None,
            parent_tool_use_id: None,
        };
        let TurnBlock::ToolCall {
            input_summary,
            input_full,
            target,
            ..
        } = one_block(block)
        else {
            panic!()
        };
        assert!(!input_summary.contains("hunter2"), "{input_summary}");
        assert!(!input_full.contains("hunter2"));
        assert!(input_full.len() <= TOOL_INPUT_CAP);
        assert!(input_full.ends_with("[truncated, full output on studio]"));
        assert_eq!(target.as_deref(), Some("/Users/x/code/blog/src/a.rs"));
    }

    #[test]
    fn a_long_summary_and_tool_name_are_cut_with_an_ellipsis() {
        let TurnBlock::ToolCall {
            tool_name,
            input_summary,
            ..
        } = one_block(call(&"n".repeat(200), &"s".repeat(500), "{}"))
        else {
            panic!()
        };
        assert!(tool_name.len() <= TOOL_NAME_CAP && tool_name.ends_with('…'));
        assert!(input_summary.len() <= SUMMARY_CAP && input_summary.ends_with('…'));
    }

    #[test]
    fn a_tool_result_is_redacted_and_capped_but_a_short_one_arrives_whole() {
        let body = format!(
            "key {AWS}\npassword=hunter2xyz\n{}\nTAIL-MARKER",
            "p".repeat(300 * 1024)
        );
        let TurnBlock::ToolResult {
            content, is_error, ..
        } = one_block(result(&body, true))
        else {
            panic!()
        };
        assert!(is_error);
        assert!(!content.contains(AWS), "{content}");
        assert!(!content.contains("hunter2xyz"));
        assert!(content.len() <= TOOL_OUTPUT_CAP);
        assert!(content.ends_with("[truncated, full output on studio]"));
        assert!(!content.contains("TAIL-MARKER"));

        let TurnBlock::ToolResult { content, .. } = one_block(result("HEAD-MARKER ok", false))
        else {
            panic!()
        };
        assert_eq!(content, "HEAD-MARKER ok");
        let TurnBlock::ToolResult { content, .. } = one_block(result("", false)) else {
            panic!()
        };
        assert_eq!(content, "", "a quiet success stays empty");
    }

    #[test]
    fn errors_questions_options_and_notes_are_redacted_and_bounded() {
        let TurnBlock::ErrorMessage { message } = one_block(TurnBlock::ErrorMessage {
            message: format!("{GH}{}", "e".repeat(5000)),
        }) else {
            panic!()
        };
        assert!(!message.contains(GH) && message.len() <= SHORT_CAP);

        let options = (0..30)
            .map(|i| AskOption {
                label: format!("opt {i} {GH}"),
                description: "d".repeat(5000),
                recommended: i == 1,
            })
            .collect();
        let TurnBlock::AskQuestion {
            question,
            options,
            multi_select,
            ..
        } = one_block(TurnBlock::AskQuestion {
            question: "q".repeat(5000),
            header: "h".into(),
            options,
            multi_select: true,
            tool_use_id: None,
        })
        else {
            panic!()
        };
        assert!(multi_select);
        assert!(question.len() <= SHORT_CAP);
        assert_eq!(options.len(), MAX_OPTIONS);
        assert!(options.iter().all(|o| !o.label.contains(GH)));
        assert!(options.iter().all(|o| o.description.len() <= SHORT_CAP));
        assert!(options[1].recommended, "the recommendation survives");
    }

    #[test]
    fn a_result_summary_is_unchanged() {
        let summary = TurnBlock::ResultSummary {
            duration_ms: 5,
            cost_usd: 0.5,
            is_error: false,
            interrupted: true,
        };
        assert_eq!(one_block(summary.clone()), summary);
    }

    #[test]
    fn origins_lose_their_bulk_and_their_secrets() {
        let mut t = turn("t0", "hi", vec![]);
        t.origin = Some(TurnOrigin::InjectedContext {
            kind: "skill".into(),
            title: "my skill".into(),
            text: format!("a whole skill {GH}"),
            truncated: false,
        });
        let turns = safe_turns(turns_msg(vec![t]));
        let Some(TurnOrigin::InjectedContext {
            kind, title, text, ..
        }) = &turns[0].origin
        else {
            panic!()
        };
        assert_eq!(
            (kind.as_str(), title.as_str(), text.as_str()),
            ("skill", "my skill", "")
        );

        let origin = TurnOrigin::PeerMessage {
            items: vec![PeerMessageItem {
                from_name: Some("claudia".into()),
                from_mode: None,
                from_socket: None,
                body: format!("{GH} {}", "b".repeat(ORIGIN_TEXT_CAP * 2)),
                truncated: false,
            }],
            omitted: 0,
        };
        let msg = ServerMsg::SessionTurnOrigin {
            tag: "cody-1".into(),
            turn_id: "t0".into(),
            origin,
            host: None,
        };
        let ServerMsg::SessionTurnOrigin {
            origin: TurnOrigin::PeerMessage { items, .. },
            ..
        } = chat_safe(msg, HOST)
        else {
            panic!()
        };
        assert!(!items[0].body.contains(GH));
        assert!(items[0].body.len() <= ORIGIN_TEXT_CAP);
        assert!(items[0].truncated);

        let local = TurnOrigin::LocalCommand {
            command: "/context".into(),
            args: String::new(),
            output: format!("out {GH}"),
            stream: "stdout".into(),
            truncated: false,
            compact: None,
        };
        let TurnOrigin::LocalCommand {
            output, truncated, ..
        } = origin_safe(local, HOST)
        else {
            panic!()
        };
        assert!(!output.contains(GH) && !truncated);

        let wake = TurnOrigin::TaskWake {
            items: vec![TaskWakeItem {
                task_id: None,
                tool_use_id: None,
                kind: "shell".into(),
                outcome: "completed".into(),
                description: format!("ran with {GH}"),
            }],
            omitted: 0,
        };
        let TurnOrigin::TaskWake { items, .. } = origin_safe(wake, HOST) else {
            panic!()
        };
        assert!(!items[0].description.contains(GH));
    }

    #[test]
    fn deltas_are_trimmed_like_snapshots() {
        let appended = |block| ServerMsg::SessionTurnDelta {
            tag: "cody-1".into(),
            delta: TurnDelta::BlockAppended {
                turn_id: "t0".into(),
                block,
            },
            host: None,
        };
        let ServerMsg::SessionTurnDelta {
            delta: TurnDelta::BlockAppended { block, .. },
            ..
        } = chat_safe(
            appended(result(&format!("{AWS} {}", "r".repeat(40_000)), false)),
            HOST,
        )
        else {
            panic!()
        };
        let TurnBlock::ToolResult { content, .. } = block else {
            panic!()
        };
        assert!(!content.contains(AWS) && content.len() <= TOOL_OUTPUT_CAP);

        let started = ServerMsg::SessionTurnDelta {
            tag: "cody-1".into(),
            delta: TurnDelta::TurnStarted {
                turn: turn("t1", GH, vec![]),
            },
            host: None,
        };
        assert!(!json(&chat_safe(started, HOST)).contains(GH));
        let errored = ServerMsg::SessionTurnDelta {
            tag: "cody-1".into(),
            delta: TurnDelta::TurnErrored {
                turn_id: "t1".into(),
                message: GH.to_string(),
                discarded: false,
            },
            host: None,
        };
        assert!(!json(&chat_safe(errored, HOST)).contains(GH));
        let completed = ServerMsg::SessionTurnDelta {
            tag: "cody-1".into(),
            delta: TurnDelta::TurnCompleted {
                turn_id: "t1".into(),
                summary: crate::ipc::stream_json::ResultSummary {
                    duration_ms: 1,
                    cost_usd: 0.0,
                    is_error: false,
                    interrupted: false,
                    budget_exhausted: false,
                },
                context_tokens: Some(3),
            },
            host: None,
        };
        assert_eq!(json(&chat_safe(completed.clone(), HOST)), json(&completed));
    }

    #[test]
    fn is_chat_safe_says_no_to_a_frame_the_trimming_would_change() {
        let dirty = turns_msg(vec![turn(
            "t0",
            "hi",
            vec![result(&format!("k {AWS}"), false)],
        )]);
        assert!(!is_chat_safe(&dirty, HOST));
        let big = turns_msg(vec![turn(
            "t0",
            "hi",
            vec![result(&"b".repeat(100 * 1024), false)],
        )]);
        assert!(!is_chat_safe(&big, HOST));
        assert!(is_chat_safe(&chat_safe(dirty, HOST), HOST));
        assert!(is_chat_safe(&chat_safe(big, HOST), HOST));
    }

    #[test]
    fn a_cap_cuts_on_a_char_boundary_at_every_offset() {
        for pad in 0..4 {
            // A multibyte char straddles the cut for some `pad`.
            let text = format!("{}{}", "a".repeat(SUMMARY_CAP - 3 - pad), "é".repeat(100));
            let TurnBlock::ToolCall { input_summary, .. } = one_block(call("Bash", &text, "{}"))
            else {
                panic!()
            };
            assert!(input_summary.len() <= SUMMARY_CAP, "{pad}");
            assert!(input_summary.ends_with('…'), "{pad}");
            let text = format!(
                "{}{}",
                "a".repeat(TEXT_CAP - 40 - pad),
                "日本語".repeat(500)
            );
            let TurnBlock::Text { text, .. } = one_block(TurnBlock::text(text)) else {
                panic!()
            };
            assert!(text.len() <= TEXT_CAP, "{pad}");
            assert!(text.ends_with("on studio]"), "{pad}");
        }
    }

    #[test]
    fn a_thirty_turn_five_mib_snapshot_is_cut_to_the_snapshot_budget() {
        let turns: Vec<Turn> = (0..30)
            .map(|i| {
                turn(
                    &format!("t{i}"),
                    "go",
                    vec![
                        call("Bash", "ls", &"i".repeat(80 * 1024)),
                        result(&"o".repeat(80 * 1024), false),
                        TurnBlock::text("t".repeat(50 * 1024)),
                    ],
                )
            })
            .collect();
        let msg = turns_msg(turns);
        assert!(json(&msg).len() > 5 * 1024 * 1024);
        let safe = chat_safe(msg, HOST);
        let ServerMsg::SessionTurns { turns, .. } = &safe else {
            panic!()
        };
        assert!(turns.len() <= CHAT_MAX_TURNS && !turns.is_empty());
        assert_eq!(turns.last().unwrap().id, "t29", "the newest turns are kept");
        assert!(
            json(&safe).len() <= CHAT_SNAPSHOT_BYTES,
            "{}",
            json(&safe).len()
        );
        assert_eq!(
            json(&chat_safe(safe.clone(), HOST)),
            json(&safe),
            "idempotent"
        );
    }

    #[test]
    fn one_enormous_turn_folds_its_oldest_steps_to_pointers() {
        let mut blocks = Vec::new();
        for i in 0..40 {
            blocks.push(call("Bash", &format!("cmd {i}"), &"i".repeat(10 * 1024)));
            blocks.push(result(&"o".repeat(15 * 1024), false));
        }
        let msg = turns_msg(vec![turn("t0", "go", blocks)]);
        let safe = chat_safe(msg, HOST);
        let ServerMsg::SessionTurns { turns, .. } = &safe else {
            panic!()
        };
        let text = json(&safe);
        assert!(text.len() <= CHAT_SNAPSHOT_BYTES);
        assert!(serde_json::to_vec(&turns[0]).unwrap().len() <= CHAT_TURN_BYTES);
        assert!(
            text.contains("[output on studio]"),
            "oldest outputs are pointers"
        );
        // The newest step is intact.
        let TurnBlock::ToolResult { content, .. } = turns[0].blocks.last().unwrap() else {
            panic!()
        };
        assert_eq!(content.len(), 15 * 1024);
        assert_eq!(json(&chat_safe(safe.clone(), HOST)), text, "idempotent");
    }

    #[test]
    fn a_turn_too_big_even_with_pointers_keeps_its_newest_blocks_behind_a_note() {
        let blocks: Vec<TurnBlock> = (0..400)
            .map(|i| TurnBlock::text(format!("{i}-{}", "w".repeat(TEXT_CAP - 10)))) // 400 x 16 KiB
            .collect();
        let msg = turns_msg(vec![turn("t0", "go", blocks)]);
        let safe = chat_safe(msg, HOST);
        let ServerMsg::SessionTurns { turns, .. } = &safe else {
            panic!()
        };
        let TurnBlock::Text { text, .. } = &turns[0].blocks[0] else {
            panic!()
        };
        assert!(
            text.starts_with('[') && text.ends_with("earlier steps are on studio]"),
            "{text}"
        );
        let TurnBlock::Text { text, .. } = turns[0].blocks.last().unwrap() else {
            panic!()
        };
        assert!(text.starts_with("399-"), "the newest block is kept");
        assert!(serde_json::to_vec(&turns[0]).unwrap().len() <= CHAT_TURN_BYTES);
        assert_eq!(
            json(&chat_safe(safe.clone(), HOST)),
            json(&safe),
            "idempotent"
        );
    }

    /// Every positive line of the two corpora, secrets in the shapes the
    /// redactor knows.
    fn corpus() -> Vec<String> {
        let mut lines = Vec::new();
        let positives = include_str!("../../tests/fixtures/sensitive_text/positives.txt");
        for line in positives.lines() {
            if line.starts_with('#') || line.trim().is_empty() {
                continue;
            }
            if let Some((_, text)) = line.split_once('\t') {
                // The fixture masks keys with U+00A6; the loaders remove it.
                lines.push(text.replace('\u{00A6}', ""));
            }
        }
        let terminal = include_str!("../../tests/fixtures/terminal_text/positive_corpus.txt");
        lines.extend(terminal.lines().map(str::to_owned));
        lines.push(terminal.to_owned());
        assert!(lines.len() > 50, "the corpora loaded");
        lines
    }

    #[test]
    fn chat_safe_is_idempotent_over_the_redaction_corpora() {
        let mut lines = corpus();
        lines.push(lines.join("\n"));
        for line in &lines {
            let msg = turns_msg(vec![turn(
                "t0",
                line,
                vec![
                    TurnBlock::text(line.clone()),
                    call("Bash", line, line),
                    result(line, false),
                ],
            )]);
            let once = chat_safe(msg, HOST);
            let twice = chat_safe(once.clone(), HOST);
            assert_eq!(json(&once), json(&twice), "not idempotent on: {line}");
            assert!(is_chat_safe(&once, HOST));
        }
    }

    #[test]
    fn a_secret_in_every_free_text_field_never_survives() {
        let secret = format!("password=hunter2xyz {GH} {AWS}");
        let mut t = turn(
            "t0",
            &secret,
            vec![
                TurnBlock::text(secret.clone()),
                call(&secret, &secret, &secret),
                result(&secret, false),
                TurnBlock::ErrorMessage {
                    message: secret.clone(),
                },
            ],
        );
        t.user_parts = vec![secret.clone(), secret.clone()];
        let out = json(&chat_safe(turns_msg(vec![t]), HOST));
        for leak in ["hunter2xyz", GH, AWS] {
            assert!(!out.contains(leak), "{leak} leaked: {out}");
        }
    }
    #[test]
    fn a_secret_inside_a_made_up_marker_is_still_redacted() {
        for text in [
            format!("[redacted: {GH}]"),
            "[redacted: password=hunter2xyz]".to_string(),
            format!("[redacted: ssn] then [redacted: {AWS}] then [redacted: api-token]"),
        ] {
            let TurnBlock::Text { text: out, .. } = one_block(TurnBlock::text(text.clone())) else {
                panic!()
            };
            for leak in [GH, "hunter2xyz", AWS] {
                assert!(!out.contains(leak), "{leak} survived in {out}");
            }
        }
    }

    #[test]
    fn every_marker_the_redactor_writes_is_known() {
        let mut seen = std::collections::BTreeSet::new();
        for text in corpus() {
            let out = Redactor::new().redact(&text).0;
            let mut rest = out.as_str();
            while let Some(at) = rest.find(MARKER_OPEN) {
                let end = rest[at..].find(']').map_or(rest.len(), |e| at + e + 1);
                seen.insert(rest[at..end].to_owned());
                rest = &rest[end..];
            }
        }
        assert!(!seen.is_empty());
        for marker in &seen {
            assert!(
                KNOWN_MARKERS.contains(&marker.as_str()),
                "the redactor writes {marker}, which chat_safe does not know"
            );
        }
    }

    // ── the cap must not create a secret ──────────────────────────────────────

    /// Text that is no secret, but is one once cut at the right byte: a key's
    /// prefix and its body run on into more key characters.
    fn secret_shapes() -> Vec<String> {
        vec![
            format!("AKIA{}", "Q".repeat(40)),
            format!("AIza{}", "a".repeat(60)),
        ]
    }

    /// `pad` units, then `secret`: long enough to be cut.
    fn padded(unit: &str, count: usize, secret: &str) -> String {
        format!("{}{secret}", unit.repeat(count))
    }

    fn assert_settled(msg: &ServerMsg, what: &str) {
        assert!(is_chat_safe(msg, HOST), "not a fixed point: {what}");
    }

    /// The pad counts that put the cut near every alignment of the secret:
    /// all of them around the cap, a coarse sweep below it.
    fn pad_counts(cap_bytes: usize, unit_len: usize) -> Vec<usize> {
        let edge = cap_bytes / unit_len;
        let mut counts: Vec<usize> = (0..=edge + 5).step_by(997).collect();
        counts.extend(edge.saturating_sub(60)..=edge + 5);
        counts
    }

    fn probe_all_paths(unit: &str, shape: &str, counts: impl Fn(usize) -> Vec<usize>) {
        for (cap_bytes, path) in [
            (TOOL_OUTPUT_CAP, "tool output"),
            (TEXT_CAP, "text"),
            (SUMMARY_CAP, "summary"),
        ] {
            for n in counts(cap_bytes) {
                let text = padded(unit, n, shape);
                let block = match path {
                    "tool output" => result(&text, false),
                    "text" => TurnBlock::text(text.clone()),
                    _ => call("Bash", &text, "x"),
                };
                let msg = turns_msg(vec![turn("t0", "hi", vec![block])]);
                let once = chat_safe(msg, HOST);
                assert_settled(&once, &format!("{path}, {n} x {unit:?} + {shape}"));
                assert!(json(&once).len() < 2 * (TOOL_OUTPUT_CAP + 1024));
            }
        }
    }

    #[test]
    fn a_cut_that_lands_on_a_key_prefix_is_still_a_fixed_point() {
        // Exactly the case: AKIA + 16 capitals, then the marker.
        for shape in secret_shapes() {
            let marker_len = Marker::Tool.text(HOST).len();
            let tail = shape.chars().last().unwrap().to_string().repeat(100);
            let text = padded(
                " ",
                TOOL_OUTPUT_CAP - marker_len - 20,
                &format!("{shape}{tail}"),
            );
            let msg = turns_msg(vec![turn("t0", "hi", vec![result(&text, false)])]);
            let once = chat_safe(msg, HOST);
            assert_settled(&once, &shape);
        }
    }

    #[test]
    fn the_cut_boundary_sweep_holds_for_every_path_and_secret_shape() {
        for shape in secret_shapes() {
            for unit in [" ", "\u{e9}", "\u{65e5}"] {
                probe_all_paths(unit, &shape, |c| pad_counts(c, unit.len()));
            }
        }
    }

    #[test]
    fn a_short_cap_is_swept_at_every_pad() {
        for shape in secret_shapes() {
            let mut counts: Vec<usize> = (0..SUMMARY_CAP + 6).collect();
            counts.sort_unstable();
            for n in counts {
                let text = padded(" ", n, &shape);
                let msg = turns_msg(vec![turn("t0", "hi", vec![call("Bash", &text, "x")])]);
                assert_settled(&chat_safe(msg, HOST), &format!("summary pad {n}"));
            }
        }
    }

    #[test]
    fn a_text_that_never_settles_becomes_the_fixed_text() {
        // The redactor grows `Authorization: Bearer <token>` on every pass of
        // its own; here the fixed point is the fallback, which every cap fits.
        assert!(UNSTABLE_TEXT.len() <= TOOL_NAME_CAP);
        assert_eq!(redact(UNSTABLE_TEXT), UNSTABLE_TEXT);
        assert_eq!(
            tidy(
                UNSTABLE_TEXT.to_owned(),
                TOOL_NAME_CAP,
                Marker::Ellipsis,
                HOST
            ),
            UNSTABLE_TEXT
        );
    }

    // ── counts and names are bounded ──────────────────────────────────────────

    #[test]
    fn user_parts_beyond_the_cap_end_in_a_count_and_stay_put_on_a_second_pass() {
        let mut t = turn("t0", "hi", vec![]);
        t.user_parts = (0..MAX_ITEMS + 30).map(|i| format!("part {i}")).collect();
        let once = chat_safe(turns_msg(vec![t]), HOST);
        let ServerMsg::SessionTurns { turns, .. } = &once else {
            panic!()
        };
        let parts = &turns[0].user_parts;
        assert_eq!(parts.len(), MAX_ITEMS);
        assert_eq!(parts[0], "part 0");
        assert_eq!(parts[MAX_ITEMS - 1], "[31 more]");
        assert_settled(&once, "user_parts");

        let mut few = turn("t0", "hi", vec![]);
        few.user_parts = (0..MAX_ITEMS).map(|i| format!("p{i}")).collect();
        let once = chat_safe(turns_msg(vec![few.clone()]), HOST);
        let ServerMsg::SessionTurns { turns, .. } = &once else {
            panic!()
        };
        assert_eq!(
            turns[0].user_parts, few.user_parts,
            "at the cap is kept whole"
        );
    }

    #[test]
    fn peer_messages_task_wakes_and_notices_are_counted_and_their_names_capped() {
        let long = format!("{GH}{}", "n".repeat(10 * NAME_CAP));
        let peer = |i: usize| PeerMessageItem {
            from_name: Some(format!("{long}{i}")),
            from_mode: Some(long.clone()),
            from_socket: Some(long.clone()),
            body: "hi".into(),
            truncated: false,
        };
        let origin = TurnOrigin::PeerMessage {
            items: (0..MAX_ITEMS + 5).map(peer).collect(),
            omitted: 2,
        };
        let msg = ServerMsg::SessionTurnOrigin {
            tag: "cody-1".into(),
            turn_id: "t0".into(),
            origin,
            host: None,
        };
        let once = chat_safe(msg, HOST);
        let ServerMsg::SessionTurnOrigin {
            origin: TurnOrigin::PeerMessage { items, omitted },
            ..
        } = &once
        else {
            panic!()
        };
        assert_eq!((items.len(), *omitted), (MAX_ITEMS, 7));
        for item in items {
            for field in [&item.from_name, &item.from_mode, &item.from_socket] {
                let field = field.as_deref().unwrap();
                assert!(field.len() <= NAME_CAP && !field.contains(GH), "{field}");
            }
        }
        assert_settled(&once, "peer messages");

        let wake = |i: usize| TaskWakeItem {
            task_id: None,
            tool_use_id: None,
            kind: "shell".into(),
            outcome: "completed".into(),
            description: format!("job {i}"),
        };
        let msg = ServerMsg::SessionTurnOrigin {
            tag: "cody-1".into(),
            turn_id: "t0".into(),
            origin: TurnOrigin::TaskWake {
                items: (0..MAX_ITEMS + 3).map(wake).collect(),
                omitted: 0,
            },
            host: None,
        };
        let once = chat_safe(msg, HOST);
        let ServerMsg::SessionTurnOrigin {
            origin: TurnOrigin::TaskWake { items, omitted },
            ..
        } = &once
        else {
            panic!()
        };
        assert_eq!((items.len(), *omitted), (MAX_ITEMS, 3));
        assert_settled(&once, "task wakes");

        let msg = ServerMsg::SessionTurnOrigin {
            tag: "cody-1".into(),
            turn_id: "t0".into(),
            origin: TurnOrigin::InjectedContext {
                kind: format!("{GH}{long}"),
                title: "t".into(),
                text: String::new(),
                truncated: false,
            },
            host: None,
        };
        let once = chat_safe(msg, HOST);
        let ServerMsg::SessionTurnOrigin {
            origin: TurnOrigin::InjectedContext { kind, .. },
            ..
        } = &once
        else {
            panic!()
        };
        assert!(kind.len() <= NAME_CAP && !kind.contains(GH));
        assert_settled(&once, "injected kind");
    }

    #[test]
    fn a_huge_turn_started_delta_with_only_fixed_parts_fits_the_frame_limit() {
        let mut t = turn("t0", &"u".repeat(10 * USER_INPUT_CAP), vec![]);
        t.user_parts = (0..5_000).map(|_| "p".repeat(USER_INPUT_CAP)).collect();
        t.origin = Some(TurnOrigin::PeerMessage {
            items: (0..5_000)
                .map(|_| PeerMessageItem {
                    from_name: Some("n".repeat(100_000)),
                    from_mode: Some("m".repeat(100_000)),
                    from_socket: Some("s".repeat(100_000)),
                    body: "b".repeat(100_000),
                    truncated: false,
                })
                .collect(),
            omitted: 0,
        });
        let msg = ServerMsg::SessionTurnDelta {
            tag: "cody-1".into(),
            delta: TurnDelta::TurnStarted { turn: t },
            host: None,
        };
        let once = chat_safe(msg, HOST);
        assert!(
            json(&once).len() <= 4 * 1024 * 1024,
            "{}",
            json(&once).len()
        );
        assert_settled(&once, "huge turn started");
    }

    // ── the Act tier's attach frames ─────────────────────────────────────────

    fn stall(tool: &str, target: &str) -> ServerMsg {
        ServerMsg::SessionApprovalStall {
            tag: "cody-1".into(),
            host: None,
            stall_id: "abcdefghijklmnop".into(),
            tool: tool.into(),
            target: target.into(),
            state: crate::ipc::protocol::StallState::Waiting,
        }
    }

    fn answered(by: &str, choice: Option<&str>) -> ServerMsg {
        ServerMsg::SessionQuestionState {
            tag: "cody-1".into(),
            host: None,
            tool_use_id: Some("toolu_q".into()),
            turn_id: "t1".into(),
            block_index: 0,
            state: QuestionState::Answered {
                by: by.into(),
                choice: choice.map(str::to_owned),
            },
        }
    }

    #[test]
    fn a_stall_with_a_short_clean_tool_and_target_is_already_chat_safe() {
        let msg = stall("Bash", "git");

        assert!(is_chat_safe(&msg, HOST));
        assert_eq!(json(&chat_safe(msg.clone(), HOST)), json(&msg));
    }

    #[test]
    fn a_stall_target_loses_its_secrets_and_is_capped_at_120_bytes() {
        let secret = chat_safe(stall("Bash", GH), HOST);
        let long = chat_safe(stall("Bash", &format!("/work/{}", "a".repeat(500))), HOST);

        let ServerMsg::SessionApprovalStall { target, .. } = &secret else {
            panic!()
        };
        assert!(!target.contains(GH), "{target}");
        let ServerMsg::SessionApprovalStall { target, .. } = &long else {
            panic!()
        };
        assert!(target.len() <= STALL_TARGET_CAP, "{}", target.len());
        assert!(
            !is_chat_safe(&stall("Bash", GH), HOST),
            "the router would drop it"
        );
        assert!(!is_chat_safe(&stall("Bash", &"a".repeat(500)), HOST));
    }

    #[test]
    fn a_stall_tool_name_loses_its_secrets_and_is_capped_at_64_bytes() {
        let msg = chat_safe(stall(&format!("{GH}{}", "T".repeat(200)), "ls"), HOST);

        let ServerMsg::SessionApprovalStall { tool, .. } = &msg else {
            panic!()
        };
        assert!(!tool.contains(GH), "{tool}");
        assert!(tool.len() <= TOOL_NAME_CAP, "{}", tool.len());
    }

    #[test]
    fn a_stalls_id_tag_and_state_are_left_alone() {
        let msg = chat_safe(stall(GH, GH), HOST);

        let ServerMsg::SessionApprovalStall {
            tag,
            stall_id,
            state,
            ..
        } = msg
        else {
            panic!()
        };
        assert_eq!(
            (tag.as_str(), stall_id.as_str(), state),
            (
                "cody-1",
                "abcdefghijklmnop",
                crate::ipc::protocol::StallState::Waiting
            )
        );
    }

    #[test]
    fn an_answered_question_loses_secrets_in_who_and_what_and_both_are_capped() {
        let msg = chat_safe(
            answered(
                &format!("{GH} {}", "d".repeat(200)),
                Some(&format!("{AWS} {}", "c".repeat(600))),
            ),
            HOST,
        );

        let ServerMsg::SessionQuestionState {
            state: QuestionState::Answered { by, choice },
            ..
        } = &msg
        else {
            panic!()
        };
        let choice = choice.as_ref().unwrap();
        assert!(!by.contains(GH) && !choice.contains(AWS), "{by} / {choice}");
        assert!(by.len() <= DEVICE_NAME_CAP, "{}", by.len());
        assert!(choice.len() <= QUESTION_TEXT_CAP, "{}", choice.len());
    }

    #[test]
    fn a_short_answer_is_chat_safe_as_it_is_and_open_and_closed_states_are_untouched() {
        assert!(is_chat_safe(
            &answered("Rivera iPhone", Some("SQLite")),
            HOST
        ));
        assert!(is_chat_safe(&answered("Rivera iPhone", None), HOST));
        for state in [
            QuestionState::Open { answerable: true },
            QuestionState::Closed,
        ] {
            let msg = ServerMsg::SessionQuestionState {
                tag: "t".into(),
                host: None,
                tool_use_id: None,
                turn_id: "t1".into(),
                block_index: 2,
                state,
            };
            assert_eq!(json(&chat_safe(msg.clone(), HOST)), json(&msg));
        }
    }

    #[test]
    fn the_device_gate_frame_is_never_changed() {
        let msg = ServerMsg::SessionDeviceGate {
            tag: "cody-1".into(),
            host: None,
            open: false,
            approvals: None,
            images: None,
        };

        assert_eq!(json(&chat_safe(msg.clone(), HOST)), json(&msg));
        assert!(is_chat_safe(&msg, HOST));
    }

    #[test]
    fn chat_safe_is_idempotent_on_the_attach_frames_whatever_they_hold() {
        let nasty = [
            GH.to_string(),
            format!("password={GH}"),
            format!("Bearer {GH}"),
            "a".repeat(5_000),
            format!("{AWS}{}", "é".repeat(300)),
            "[redacted: api-token]".to_string(),
            format!("Bearer [redacted: bearer-token] {GH}"),
            "\u{202e}\u{200b}tricky\n\n".to_string(),
        ];
        for text in &nasty {
            for msg in [
                stall(text, text),
                answered(text, Some(text)),
                answered(text, None),
            ] {
                let once = chat_safe(msg, HOST);

                let twice = chat_safe(once.clone(), HOST);

                assert_eq!(json(&once), json(&twice), "{text:?}");
                assert!(is_chat_safe(&once, HOST), "{text:?}");
            }
        }
    }

    // ── agent visuals ─────────────────────────────────────────────────────────

    const VID: &str = "v_3q2LxV0dQ6m8f1Zt4bKc9A";

    fn offer(title: Option<&str>, description: &str) -> VisualOffer {
        VisualOffer {
            visual_id: VID.into(),
            visual_kind: crate::ipc::visual_wire::VisualKind::Picture,
            title: title.map(str::to_owned),
            description: description.into(),
            media_type: crate::ipc::act::images::ImageMediaType::Jpeg,
            width: 1600,
            height: 1000,
            bytes: 419_840,
            expires_at: "2026-12-20T20:41:07Z".parse().unwrap(),
        }
    }

    fn visual_note(visual: VisualOffer) -> TurnBlock {
        TurnBlock::Note {
            note_kind: NoteKind::Visual,
            text: visual.note_text(),
            ts: "2026-12-19T20:41:07Z".parse().unwrap(),
            visual: Some(visual),
        }
    }

    fn picture_call(input_full: &str, target: Option<&str>) -> TurnBlock {
        TurnBlock::ToolCall {
            tool_name: "mcp__nostromo__nostromo_show_picture".into(),
            input_summary: "Sheet".into(),
            input_full: input_full.into(),
            tool_use_id: Some("t1".into()),
            target: target.map(str::to_owned),
            ts: None,
            parent_tool_use_id: None,
        }
    }

    fn only_block(msg: ServerMsg) -> TurnBlock {
        safe_turns(msg).remove(0).blocks.remove(0)
    }

    #[test]
    fn a_visual_note_survives_and_a_second_pass_changes_nothing() {
        let blocks = vec![
            // As the transcript writes it: pretty, sorted, without a path.
            picture_call(
                &serde_json::to_string_pretty(
                    &serde_json::json!({"description": "d", "title": "Sheet"}),
                )
                .unwrap(),
                None,
            ),
            visual_note(offer(Some("Sheet"), "Twelve icons\nin two rows")),
        ];
        let msg = turns_msg(vec![turn("t1", "show", blocks)]);
        let once = chat_safe(msg.clone(), HOST);
        assert!(is_chat_safe(&msg, HOST), "an unchanged frame is chat safe");
        assert_eq!(json(&once), json(&chat_safe(once.clone(), HOST)));
    }

    #[test]
    fn secrets_in_the_title_and_description_are_redacted() {
        let note = visual_note(offer(
            Some(&format!("key {GH}")),
            &format!("token {GH} here"),
        ));
        let TurnBlock::Note {
            visual: Some(v), ..
        } = only_block(turns_msg(vec![turn("t1", "x", vec![note])]))
        else {
            panic!("the note stays");
        };
        assert!(!v.title.unwrap().contains(GH));
        assert!(!v.description.contains(GH));
    }

    #[test]
    fn the_caps_land_in_characters_and_control_characters_go() {
        let long_title = "é".repeat(200);
        let long_description = format!("a\r\nb\u{7}{}", "ü".repeat(600));
        let note = visual_note(offer(
            Some(&format!("one\ntwo\t{long_title}")),
            &long_description,
        ));
        let TurnBlock::Note {
            visual: Some(v), ..
        } = only_block(turns_msg(vec![turn("t1", "x", vec![note])]))
        else {
            panic!("the note stays");
        };
        let title = v.title.unwrap();
        assert_eq!(title.chars().count(), 120);
        assert!(title.starts_with("one two "));
        assert_eq!(v.description.chars().count(), 500);
        assert!(v.description.starts_with("a\nb"));
        assert!(!v.description.contains('\u{7}') && !v.description.contains('\r'));
    }

    #[test]
    fn an_empty_title_goes_and_an_empty_description_or_a_bad_number_drops_the_visual() {
        let mut v = offer(Some("  \n "), "d");
        let TurnBlock::Note {
            visual: Some(kept), ..
        } = only_block(turns_msg(vec![turn(
            "t1",
            "x",
            vec![visual_note(v.clone())],
        )]))
        else {
            panic!("kept");
        };
        assert_eq!(kept.title, None);
        v.description = " \u{7} ".into();
        let mut wide = offer(None, "d");
        wide.width = 2049;
        let mut heavy = offer(None, "d");
        heavy.bytes = 1_048_577;
        let mut bad_id = offer(None, "d");
        bad_id.visual_id = "v_nope".into();
        for bad in [v, wide, heavy, bad_id] {
            let block = only_block(turns_msg(vec![turn("t1", "x", vec![visual_note(bad)])]));
            assert!(matches!(
                block,
                TurnBlock::Note {
                    visual: None,
                    note_kind: NoteKind::Visual,
                    ..
                }
            ));
        }
    }

    #[test]
    fn an_unknown_visual_kind_keeps_its_common_fields() {
        let mut v = offer(Some("Chart"), "d");
        v.visual_kind = crate::ipc::visual_wire::VisualKind::Unknown;
        let block = only_block(turns_msg(vec![turn(
            "t1",
            "x",
            vec![visual_note(v.clone())],
        )]));
        assert!(matches!(block, TurnBlock::Note { visual: Some(ref kept), .. } if *kept == v));
    }

    #[test]
    fn a_fifth_visual_in_a_turn_is_removed() {
        let blocks: Vec<TurnBlock> = (0..6).map(|_| visual_note(offer(None, "d"))).collect();
        let turns = safe_turns(turns_msg(vec![turn("t1", "x", blocks)]));
        assert_eq!(turns[0].blocks.len(), 4);
        // And the primary drops a satellite's frame that carried more.
        let six: Vec<TurnBlock> = (0..5).map(|_| visual_note(offer(None, "d"))).collect();
        assert!(!is_chat_safe(&turns_msg(vec![turn("t1", "x", six)]), HOST));
    }

    #[test]
    fn a_path_in_the_pictures_input_never_survives() {
        let input = r#"{"path":"/tmp/CANARY-secret.png","title":"Sheet","description":"d","extra":"CANARY"}"#;
        for target in [None, Some("/tmp/CANARY-secret.png")] {
            let msg = turns_msg(vec![turn("t1", "x", vec![picture_call(input, target)])]);
            assert!(
                !is_chat_safe(&msg, HOST),
                "a frame with the path is not chat safe"
            );
            let TurnBlock::ToolCall {
                input_full,
                input_summary,
                target,
                ..
            } = only_block(msg)
            else {
                panic!("a call");
            };
            assert!(!input_full.contains("CANARY"), "{input_full}");
            assert_eq!(input_summary, "Sheet");
            assert_eq!(target, None);
        }
        // Garbage in the call's input is replaced, not carried.
        let garbage = picture_call("/tmp/CANARY-secret.png is not json", None);
        let TurnBlock::ToolCall { input_full, .. } =
            only_block(turns_msg(vec![turn("t1", "x", vec![garbage])]))
        else {
            panic!("a call");
        };
        assert_eq!(input_full, format!("[input on {HOST}]"));
    }

    #[test]
    fn the_pointer_fit_turn_writes_survives_a_second_pass() {
        let note = format!("[input on {HOST}]");
        let msg = turns_msg(vec![turn("t1", "x", vec![picture_call(&note, None)])]);
        assert!(is_chat_safe(&msg, HOST));
    }
}
